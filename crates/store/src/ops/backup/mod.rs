//! `bigbrotr backup run`, `backup verify` (`verify`), `backup list` (`list`) and their target, manifest and lock.
//! `backup run` (docs/spec/deploy.md#backup, docs/spec/cli.md#backup): under the job lock `backup`, expiry,
//! then the PostgreSQL tables from one instant, each changed record partition as a ClickHouse `BACKUP` piece chained on
//! the piece of the newest complete manifest, the config files, `BACKUP.json` last, and expiry again. No step reads or
//! writes a key: the PostgreSQL tables and the config files hold none, and the S3 credentials go to ClickHouse only
//! as the named collection.

pub mod list;
pub mod manifest;
pub mod target;
pub mod verify;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::list::ListDoc;
use self::manifest::{Choice, Manifest, ManifestFormat, PostgresFile, TableEntry};
use self::target::{Target, failed, safe_segment};
use self::verify::{NO_DROP_LIMIT, Scope, Verify, VerifyDoc, space};
use super::bulk::{self, Ids};
use super::page::Page;
use super::{Begin, Facts, Hooks, Plan, restore};
use crate::disk::DiskFreeMin;
use crate::migrations::secret::{O_NONBLOCK, read_secret};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::{backup_proof, job};
use crate::{Error, Store, ch_error, interrupt, pg_error};

/// A command waits this long for the job lock `backup`, then exits 1 and names the holder (start value).
pub const LOCK_WAIT: Duration = Duration::from_secs(60);

/// The longest wait for a `BACKUP` of a killed run to end before expiry (start value), and the time between two reads.
const DRAIN_WAIT: Duration = Duration::from_secs(3_600);
const DRAIN_POLL: Duration = Duration::from_secs(1);

/// The record tables in the reverse order of the write chain: a restored backup has no sighting without its event and
/// no session beyond the data. The other record tables follow in name order.
pub(crate) const ORDER: [&str; 5] = ["sessions", "samples", "sightings", "transitions", "events"];

/// The markers of the block of `.env` that `config env` writes; the lines between them are not the operator's.
const ENV_BLOCK: (&str, &str) = ("# >>> bigbrotr config env", "# <<< bigbrotr config env");

#[derive(clap::Subcommand, Debug)]
pub enum BackupCmd {
    /// Back up the changed partitions, PostgreSQL and the config files to BIGBROTR_BACKUP_URL
    Run {
        /// A name for this backup; the newest backup with a tag is kept apart from the 35 days
        #[arg(long, value_name = "T", value_parser = tag)]
        tag: Option<String>,
        #[arg(skip)]
        facts: Facts,
    },
    /// Prove a backup now: the next partition of the newest one, or of <ID>; every partition with --all
    Verify {
        /// The backup id or its tag; the newest backup when absent
        id: Option<String>,
        /// Every partition of the backup, one at a time, in the space of one
        #[arg(long, requires = "id")]
        all: bool,
        #[arg(skip)]
        facts: Facts,
    },
    /// The complete backups at the target, newest first
    #[command(after_help = "Examples:\n  bigbrotr backup list --json --all | jq -c '.items[]'")]
    List {
        /// An s3:// backup target, before .env names BIGBROTR_BACKUP_URL
        #[arg(long, value_name = "URL")]
        from: Option<String>,
        #[command(flatten)]
        page: Page,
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

/// One file of the installation copied into the backup: `bigbrotr.toml`, or `env`, the operator's lines of `.env`.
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
    pub lock_wait: Duration,
    /// `[resources] disk_free_min`: the history guard of the room check before each piece read.
    pub disk_free_min: DiskFreeMin,
    /// The daily run of maintain, which the busy message of another command names.
    pub daily: bool,
}

impl BackupCmd {
    /// The command of the binary: the target and the checked configuration file of `Facts`; for `run` the config
    /// files: that file, which the check has just read, so a failed read or a path that is not a regular file is a
    /// refusal (`read_again`); and the `.env` of the working folder (the install folder in the `cli` container) when
    /// it exists (`read_env`).
    pub async fn run(self, store: &Store, begin: Begin<'_>) -> Result<Report, Error> {
        match self {
            BackupCmd::Run { tag, facts } => {
                let (target, plan) = refused(store, planned(tag, &facts)).await?;
                run(store, &target, plan).await.map(Report::Run)
            }
            BackupCmd::Verify { id, all, facts } => {
                let scope = if all { Scope::All } else { Scope::Next };
                let v = Verify {
                    disk_free_min: facts.config("backup verify")?.disk_free_min,
                    lock_wait: LOCK_WAIT,
                    sample: verify::SAMPLE,
                    daily: facts.daily,
                };
                let target = facts.target()?;
                let stop = all.then(verify::stop);
                if let Some(stop) = &stop {
                    begin(&Plan::Stop(stop.clone()));
                }
                let hooks = Hooks::default();
                let ctrl_c = interrupt::ctrl_c();
                let mut doc =
                    verify::run_until(store, &target, id.as_deref(), scope, &v, hooks, ctrl_c)
                        .await?
                        .into_doc()?;
                doc.stop = stop;
                Ok(Report::Verify(doc))
            }
            // One page: `--all` is the walk of the binary, which runs this command once a page.
            BackupCmd::List { from, page, facts } => {
                let target = facts.target_from(from.as_deref())?;
                list::page(store, &target, page.rows(), page.cursor.as_deref())
                    .await
                    .map(Report::List)
            }
        }
    }
}

/// The target and the run of `backup run`, from the checked file, the target and the `.env` of `facts`.
fn planned(tag: Option<String>, facts: &Facts) -> Result<(Target, Run), Error> {
    let checked = facts.config("backup run")?;
    let target = facts.target()?;
    let mut config = vec![ConfigFile {
        name: "bigbrotr.toml",
        bytes: read_again(&checked.path)?,
    }];
    if let Some(bytes) = read_env(Path::new(".env"))? {
        config.push(ConfigFile {
            name: "env",
            bytes: env_lines(&String::from_utf8_lossy(&bytes)).into_bytes(),
        });
    }
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let plan = Run {
        at,
        tag,
        config,
        lock_wait: LOCK_WAIT,
        disk_free_min: checked.disk_free_min,
        daily: facts.daily,
    };
    Ok((target, plan))
}

/// The `result` of a check of `backup run` before the job lock. A refusal gets a `failed` row, so `status backup` names
/// the error of a daily backup that never starts. An installation with no target has no backup to fail.
async fn refused<T>(store: &Store, result: Result<T, Error>) -> Result<T, Error> {
    if let Err(e) = &result
        && !matches!(e, Error::NoBackupTarget)
        && let Err(e) =
            job::backup_refused(store.postgres(), SystemTime::now(), &e.to_string()).await
    {
        tracing::warn!(error = %e, "the refusal of the backup was not written: `status backup` does not show it");
    }
    result
}

/// The document of a backup command.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Report {
    Run(RunDoc),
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

/// The bytes of the checked configuration file `path`, which the check of the app has read once already
/// (`read_regular`); a missing file is a refusal too.
fn read_again(path: &Path) -> Result<Vec<u8>, Error> {
    read_regular(
        path,
        "a copy of it is not the bytes that the check read",
        "give -c the path of bigbrotr.toml in the install folder",
    )?
    .ok_or_else(|| unreadable(path, std::io::ErrorKind::NotFound))
}

/// The bytes of `.env` at `path` (`read_regular`), `None` when it does not exist.
fn read_env(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    read_regular(
        path,
        "its lines cannot be copied",
        "make .env in the install folder a regular file",
    )
}

/// The bytes of a config file that `backup run` copies, `None` when `path` does not exist. Only a regular file: a
/// pipe (`-c /dev/stdin`, `-c <(…)`), a FIFO or a device gives its bytes to the first read, so a second read copies
/// none or other bytes, and the open of a FIFO waits for a writer that has ended (review of #1845). The type is read on
/// the path, so such a file there is never opened, and again on the opened file (`read_checked`).
fn read_regular(path: &Path, why: &str, fix: &str) -> Result<Option<Vec<u8>>, Error> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unreadable(path, e.kind())),
        Ok(checked) => read_checked(path, &checked, why, fix).map(Some),
    }
}

/// `read_regular` once `checked`, the facts of the path, is read. A file of another type is refused with `<path> is
/// not a regular file, so <why>` and `fix`, before the job lock. The file is opened with `O_NONBLOCK`
/// (`open_nonblocking`) and its type read again on the opened file: a FIFO put in place of the checked file after
/// `checked` was read opens at once, with no writer too, and is refused (review of #1882).
fn read_checked(path: &Path, checked: &Metadata, why: &str, fix: &str) -> Result<Vec<u8>, Error> {
    let cannot = |e: std::io::Error| unreadable(path, e.kind());
    let not_regular = || Error::BackupRefused {
        reason: format!("{} is not a regular file, so {why}", path.display()),
        fix: fix.to_owned(),
    };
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

/// The refusal of a config file that `backup run` copies and cannot read.
fn unreadable(path: &Path, kind: std::io::ErrorKind) -> Error {
    Error::BackupRefused {
        reason: format!("{} cannot be read: {kind}", path.display()),
        fix: "make the file readable by the user of bigbrotr".to_owned(),
    }
}

/// The operator's lines of `.env`: every line outside the block that `config env` writes.
pub fn env_lines(text: &str) -> String {
    let mut inside = false;
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with(ENV_BLOCK.0) {
            inside = true;
        } else if line.starts_with(ENV_BLOCK.1) {
            inside = false;
        } else if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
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
    /// Complete backups outside the kept set.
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

impl RunDoc {
    /// The text of docs/spec/cli.md#backup.
    pub fn render(&self, marks: super::Marks) -> String {
        let mut out = format!(
            "backup {} -> {} · job lock backup held\n",
            self.id, self.target
        );
        out.push_str(&expiry_line("before", self.expiry_before));
        out.push_str(&format!(
            "postgres     {} tables copied in one transaction (COPY text, zstd) · {} rows · {} bytes\n",
            self.postgres.tables,
            super::thousands(self.postgres.rows),
            super::thousands(self.postgres.bytes)
        ));
        for t in &self.tables {
            let changed = t.bases.len() + t.increments.len();
            let mut kinds: Vec<String> = t.bases.iter().map(|p| format!("{p} base")).collect();
            kinds.extend(t.increments.iter().map(|p| format!("{p} increment")));
            out.push_str(&format!(
                "{:<12} {} partitions · {changed} changed{}{} · {} unchanged\n",
                t.table,
                t.partitions,
                if kinds.is_empty() { "" } else { ": " },
                kinds.join(", "),
                t.partitions
                    .saturating_sub(u64::try_from(changed).unwrap_or(u64::MAX))
            ));
        }
        out.push_str(&format!(
            "config       {} (no secrets)\n",
            if self.config.is_empty() {
                "none found".to_owned()
            } else {
                self.config.join(", ")
            }
        ));
        out.push_str("derived      locators skipped: rebuilt after a restore\n");
        out.push_str(&format!(
            "manifest     {} BACKUP.json · {} pieces named, {} of them from earlier backups\n",
            marks.ok, self.pieces, self.pieces_shared
        ));
        out.push_str(&expiry_line("after", self.expiry_after));
        out.push_str(&format!(
            "{} backup {} · {} s\n",
            marks.ok, self.id, self.elapsed_s
        ));
        out
    }
}

fn expiry_line(when: &str, e: Expired) -> String {
    format!(
        "expiry       {when}: {} backups outside the kept set, {} incomplete backups, {} pieces that no kept backup \
         names removed\n",
        e.backups, e.incomplete, e.pieces
    )
}

/// One backup to `target`. A `file://` target on the file system of the ClickHouse data is refused before the lock.
pub async fn run(store: &Store, target: &Target, run: Run) -> Result<RunDoc, Error> {
    act(store, target, run, Hooks::default()).await
}

/// `run` with the hooks of a test: an `Await` at a `Point` acts in the middle of a run. A backup has no kill point.
pub async fn run_with(
    store: &Store,
    target: &Target,
    run: Run,
    hooks: Hooks<'_, Point>,
) -> Result<RunDoc, Error> {
    act(store, target, run, hooks).await
}

/// A point of the copy of the record tables; only the testkit names one, so a release build constructs no variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// After the `count()` of this table, before the first `BACKUP` of its partitions.
    Counted(&'static str),
    /// After the first `BACKUP` of a partition of this table, before the rows of its piece are read.
    Copied(&'static str),
    /// After the first `RESTORE` of a piece of this table into the scratch database, before its `count()` and the
    /// drop.
    Restored(&'static str),
    /// After the second read of the partitions, before the manifest.
    Checked,
}

async fn act(
    store: &Store,
    target: &Target,
    run: Run,
    mut hooks: Hooks<'_, Point>,
) -> Result<RunDoc, Error> {
    let started = Instant::now();
    if matches!(target, Target::File { .. }) {
        refused(store, refuse_same_file_system(store).await).await?;
    }
    let (id, cutoff) = ids(store, run.at).await?;
    let lock = Lock::take(
        store,
        run.lock_wait,
        job::BACKUP_RUN,
        run.daily,
        &id,
        run.tag.as_deref(),
    )
    .await?;
    let result = backup(store, target, &run, &id, &cutoff, &lock, &mut hooks).await;
    let ended = lock
        .end(result.as_ref().err(), result.as_ref().ok().map(|(_, m)| m))
        .await;
    let (mut doc, _) = result.map_err(|e| match e {
        // A failure after the first write says what is left at the target.
        Error::BackupFailed { detail, fix } if !detail.contains("nothing was") => Error::BackupFailed {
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
                    fix: "bigbrotr config env, then docker compose up -d".to_owned(),
                });
            }
        }
    }
    Ok(())
}

/// The backup id of `at` and the id of 35 days before it, by the clock of the caller.
async fn ids(store: &Store, at: i64) -> Result<(String, String), Error> {
    let keep = manifest::KEEP_DAYS * 86_400;
    store
        .clickhouse()
        .query(&format!(
            "SELECT formatDateTime(toDateTime({at}, 'UTC'), '%Y-%m-%dT%H%iZ', 'UTC'), \
                    formatDateTime(toDateTime({at} - {keep}, 'UTC'), '%Y-%m-%dT%H%iZ', 'UTC')"
        ))
        .fetch_one::<(String, String)>()
        .await
        .map_err(ch_error("the backup id"))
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

    /// The session of the lock: the statements of the command that must run while it holds the lock.
    pub(crate) fn pg(&self) -> &tokio_postgres::Client {
        &self.lock.pg
    }

    /// The `job` row of the run gets its end with what `status` shows of it, from PostgreSQL alone: the `error`, and the
    /// verify cycle on `newest`, the newest complete backup, which only a holder of this lock changes. The lock ends
    /// with the session.
    pub(crate) async fn end(
        self,
        error: Option<&Error>,
        newest: Option<&Manifest>,
    ) -> Result<(), Error> {
        let Some(id) = self.job else {
            return Ok(());
        };
        let cycle = match newest {
            None => None,
            Some(m) => {
                let (cycle, done) = verify::cycle_of(self.pg(), m).await?;
                Some(job::Cycle {
                    cycle,
                    done,
                    total: u64::try_from(m.tables.len()).unwrap_or(u64::MAX),
                })
            }
        };
        let error = error.map(Error::to_string);
        job::end_backup(self.pg(), id, SystemTime::now(), cycle, error.as_deref()).await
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

/// The manifests at the target: the complete ones, newest last, and the ids of folders with no manifest.
pub(crate) async fn manifests(target: &Target) -> Result<(Vec<Manifest>, Vec<String>), Error> {
    let mut complete = Vec::new();
    let mut incomplete = Vec::new();
    for id in target.children("backups").await? {
        match manifest_of(target, &id).await? {
            None => incomplete.push(id),
            Some(m) => complete.push(m),
        }
    }
    complete.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((complete, incomplete))
}

/// The manifest of the folder `backups/<id>`; `None` for a folder with none.
async fn manifest_of(target: &Target, id: &str) -> Result<Option<Manifest>, Error> {
    let Some(bytes) = target.get(&format!("backups/{id}/BACKUP.json")).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .ok()
        .filter(|m: &Manifest| m.id == id && m.format == ManifestFormat::V1)
        .map(Some)
        .ok_or_else(|| Error::BackupFailed {
            detail: format!(
                "backups/{id}/BACKUP.json at the target is not a bigbrotr.backup/1 manifest of backup {id}; nothing \
                 was written or deleted"
            ),
            fix: format!("check the target; move backups/{id} out of it if that backup is damaged"),
        })
}

/// The backup of `all` (`manifests`) that `id` names: the one with this id, else the newest one with this tag
/// (docs/spec/cli.md#backup). With none, exit 4.
pub(crate) fn named<'a>(
    all: &'a [Manifest],
    id: &str,
    target: &Target,
) -> Result<&'a Manifest, Error> {
    all.iter()
        .find(|m| m.id == id)
        .or_else(|| all.iter().rev().find(|m| m.tag.as_deref() == Some(id)))
        .ok_or_else(|| Error::BackupNotFound {
            detail: format!("no complete backup {id} at {}", target.shown()),
            fix: "bigbrotr backup list names the complete backups".to_owned(),
        })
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
/// never wrote their manifest, then every piece that no kept manifest names.
async fn expire(target: &Target, cutoff: &str) -> Result<Expired, Error> {
    let (all, incomplete) = manifests(target).await?;
    let kept = manifest::kept(&all, cutoff);
    let mut done = Expired::default();
    for m in all.iter().filter(|m| !kept.contains(&m.id)) {
        remove_backup(target, &m.id).await?;
        done.backups += 1;
    }
    for id in &incomplete {
        if target.remove(&format!("backups/{id}")).await? {
            done.incomplete += 1;
        }
    }
    let needed = manifest::needed(all.iter().filter(|m| kept.contains(&m.id)));
    for table in target.children("pieces").await? {
        for partition in target.children(&format!("pieces/{table}")).await? {
            for id in target
                .children(&format!("pieces/{table}/{partition}"))
                .await?
            {
                let piece = manifest::piece_path(&table, &partition, &id);
                if !needed.contains(&piece) && target.remove(&piece).await? {
                    done.pieces += 1;
                }
            }
        }
    }
    Ok(done)
}

/// The manifest goes first: a crash after it leaves a folder that the next run sees as incomplete.
async fn remove_backup(target: &Target, id: &str) -> Result<(), Error> {
    let folder = format!("backups/{id}");
    target.delete(&format!("{folder}/BACKUP.json")).await?;
    target.remove(&folder).await.map(drop)
}

async fn backup(
    store: &Store,
    target: &Target,
    run: &Run,
    id: &str,
    cutoff: &str,
    lock: &Lock,
    hooks: &mut Hooks<'_, Point>,
) -> Result<(RunDoc, Manifest), Error> {
    let ch = store.clickhouse();
    target.write_collection(ch).await?;
    drain(store, target).await?;
    let reader = PieceReader::open(store, run.disk_free_min).await?;
    let expiry_before = expire(target, cutoff).await?;
    let (existing, _) = manifests(target).await?;
    if existing.iter().any(|m| m.id == id) {
        return Err(Error::BackupFailed {
            detail: format!(
                "backup {id} exists at the target: one backup per minute; nothing was written"
            ),
            fix: "run it again in a minute".to_owned(),
        });
    }
    let newest = existing.last();

    let (postgres, files, (pg_schema, pg_files), cut) =
        copy_postgres(lock.pg(), target, id).await?;
    let Copied {
        tables,
        entries,
        written,
    } = copy_clickhouse(store, target, &reader, id, newest, hooks).await?;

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
        tag: run.tag.clone(),
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        database: reader.record.clone(),
        bytes_written: written + postgres.bytes + config_bytes,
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
        postgres: files,
        config: config.clone(),
    };
    let json = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| failed(format!("the manifest cannot be written: {e}")))?;
    target
        .put(&format!("backups/{id}/BACKUP.json"), json)
        .await?;

    // After the manifest: a run that stops before it leaves the marks, and the next one starts the new bases again.
    backup_proof::end_marks(lock.pg()).await?;
    let expiry_after = expire(target, cutoff).await?;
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
        elapsed_s: 0,
    };
    Ok((doc, manifest))
}

/// The PostgreSQL table that no backup holds: its block ranges are those of this ClickHouse, and `RESTORE` gives each
/// part new block numbers, so on another host `doctor` would take every range for a lost part.
const NOT_COPIED: &str = "part_snapshot";

/// Every table of the PostgreSQL database but `NOT_COPIED`, `COPY ... TO STDOUT` in text format, in one
/// `REPEATABLE READ READ ONLY` transaction, so all come from one instant; with the ledger version, the fingerprints of
/// the ledger by version, and the last acknowledged epoch of that instant.
async fn copy_postgres(
    pg: &tokio_postgres::Client,
    target: &Target,
    id: &str,
) -> Result<
    (
        PostgresDone,
        Vec<PostgresFile>,
        (u32, Vec<String>),
        manifest::Cut,
    ),
    Error,
> {
    pg.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(pg_error("begin the PostgreSQL copy"))?;
    let tables: Vec<String> = pg
        .query(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema() AND tablename <> $1 ORDER BY 1",
            &[&NOT_COPIED],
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
    let cut = pg
        .query_opt(
            "SELECT epoch, ins FROM batch ORDER BY epoch DESC LIMIT 1",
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
        let mut raw = Vec::new();
        while let Some(chunk) = stream.next().await {
            raw.extend_from_slice(&chunk.map_err(pg_error(at.clone()))?);
        }
        // The text format ends each row with a newline and writes a newline in a value as \n.
        let rows = u64::try_from(raw.iter().filter(|b| **b == b'\n').count()).unwrap_or(u64::MAX);
        let packed = zstd::encode_all(raw.as_slice(), 0)
            .map_err(|e| failed(format!("compress the copy of {table}: {e}")))?;
        let file = format!("postgres/{table}.copy.zst");
        let hash = blake3::hash(&packed).to_hex().to_string();
        done.tables += 1;
        done.rows += rows;
        done.bytes += u64::try_from(packed.len()).unwrap_or(u64::MAX);
        target.put(&format!("backups/{id}/{file}"), packed).await?;
        files.push(PostgresFile {
            table,
            rows,
            file,
            blake3: hash,
        });
    }
    pg.batch_execute("COMMIT")
        .await
        .map_err(pg_error("end the PostgreSQL copy"))?;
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
    table: String,
    partition_id: String,
    /// A part was written at or after the start minute of the newest complete manifest.
    changed: u8,
    /// The highest block number of its parts.
    top: i64,
}

/// What the copy of the record tables did.
struct Copied {
    tables: Vec<TableDone>,
    /// The manifest entries.
    entries: Vec<TableEntry>,
    /// The bytes that the `BACKUP`s of this run wrote.
    written: u64,
}

/// The active parts by partition of the record tables: those on the storage policy record, and the ledger, so a
/// restore brings its migrations.
const RECORD_PARTS: &str = "FROM system.parts \
     WHERE database = currentDatabase() AND active AND table IN ( \
         SELECT name FROM system.tables WHERE database = currentDatabase() \
         AND (storage_policy = 'record' OR name = 'schema_migrations')) \
     GROUP BY table, partition_id ORDER BY table, partition_id";

/// Each partition of each record table: the same piece as the newest complete manifest, or a `BACKUP` as a base or an
/// increment on that manifest's piece.
///
/// `rows` of a copied partition is read from its piece after its `BACKUP` (`PieceReader`), never from the table: the
/// table changes under the run, in both directions. An uncopied partition keeps the `rows` of the entry it names again.
///
/// `prune` and `keep` hold another lock, so a partition can go while the run copies: after its `count()` (its `BACKUP`
/// then passes and copies nothing, measured) or, unchanged, after the first read (its old piece then holds a pruned
/// month). So the partitions are read again after the last `BACKUP`, and an entry stays only when a part that the
/// first read saw, or a merge or mutation of one, is still active. A drop takes every part, and a part written after
/// it has a higher block number (measured: 1 to 3 before, 6 after), so a partition that was dropped and got a row
/// again leaves this manifest too; the next run copies it as a base. A drop after the second read leaves a named
/// piece that holds its rows.
async fn copy_clickhouse(
    store: &Store,
    target: &Target,
    reader: &PieceReader,
    id: &str,
    newest: Option<&Manifest>,
    hooks: &mut Hooks<'_, Point>,
) -> Result<Copied, Error> {
    let ch = store.clickhouse();
    let since = newest.map_or_else(
        || "toDateTime(0)".to_owned(),
        |m| format!("parseDateTime('{}', '%Y-%m-%dT%H%iZ', 'UTC')", m.id),
    );
    let partitions: Vec<Partition> = ch
        .query(&format!(
            "SELECT table, partition_id, toUInt8(max(modification_time) >= {since}) AS changed, \
                    max(max_block_number) AS top {RECORD_PARTS}"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of system.parts"))?;
    let bad: BTreeSet<(String, String)> = store
        .postgres()
        .query(
            "SELECT tbl, partition FROM backup_proof WHERE chain_bad",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let last = manifest::entries(newest);
    let tops: BTreeMap<(String, String), i64> = partitions
        .iter()
        .map(|p| ((p.table.clone(), p.partition_id.clone()), p.top))
        .collect();
    let mut by_table: BTreeMap<String, Vec<Partition>> = BTreeMap::new();
    for p in partitions {
        by_table.entry(p.table.clone()).or_default().push(p);
    }
    let mut order: Vec<String> = ORDER
        .iter()
        .filter(|t| by_table.contains_key(**t))
        .map(|t| (*t).to_owned())
        .collect();
    order.extend(
        by_table
            .keys()
            .filter(|t| !ORDER.contains(&t.as_str()))
            .cloned(),
    );

    let mut tables = Vec::new();
    let mut entries = Vec::new();
    let mut written = 0;
    for table in order {
        let parts = by_table.remove(&table).unwrap_or_default();
        let counts = counts(store, &table).await?;
        hooks
            .reached(|at| matches!(at, Point::Counted(t) if *t == table))
            .await;
        let mut done = TableDone {
            table: table.clone(),
            partitions: 0,
            bases: Vec::new(),
            increments: Vec::new(),
        };
        for p in parts {
            if !safe_segment(&p.table) || !safe_segment(&p.partition_id) {
                return Err(failed(format!(
                    "the partition {:?} of {:?} has a name no folder can take",
                    p.partition_id, p.table
                )));
            }
            let key = (p.table.clone(), p.partition_id.clone());
            let chain_bad = bad.contains(&key);
            let piece = manifest::piece_path(&p.table, &p.partition_id, id);
            let now = counts.get(&p.partition_id).copied().unwrap_or(0);
            let named = last.get(&key);
            let choice = manifest::choose(named, now, p.changed != 0, chain_bad);
            let (piece, mut chain, mut sizes) = match choice {
                // Not copied: the entry of the newest manifest again, with the rows of its piece.
                Choice::Same => {
                    entries.extend(named.cloned());
                    continue;
                }
                Choice::Increment { base, chain } => {
                    match backup_piece(store, target, &reader.ids, &p, &piece, Some(&base)).await {
                        Ok(sizes) => {
                            done.increments.push(p.partition_id.clone());
                            (piece, chain, sizes)
                        }
                        // The named base is gone at the target: a piece that cannot chain starts a new base.
                        Err(Error::ClickHouse { source, .. })
                            if source.to_string().contains("BACKUP_NOT_FOUND") =>
                        {
                            target.remove(&piece).await?;
                            let sizes =
                                backup_piece(store, target, &reader.ids, &p, &piece, None).await?;
                            done.bases.push(p.partition_id.clone());
                            (piece, Vec::new(), sizes)
                        }
                        Err(e) => return Err(e),
                    }
                }
                Choice::Base => {
                    let sizes = backup_piece(store, target, &reader.ids, &p, &piece, None).await?;
                    done.bases.push(p.partition_id.clone());
                    (piece, Vec::new(), sizes)
                }
            };
            written += sizes.compressed_size;
            hooks
                .reached(|at| matches!(at, Point::Copied(t) if *t == table))
                .await;
            let rows = loop {
                match reader
                    .rows(store, target, &p.table, &piece, sizes.total_size, hooks)
                    .await?
                {
                    Ok(rows) => break rows,
                    // The chain under the increment is damaged at the target: a piece that does not restore
                    // starts a new base, as one that cannot chain does.
                    Err(_) if !chain.is_empty() => {
                        target.remove(&piece).await?;
                        sizes = backup_piece(store, target, &reader.ids, &p, &piece, None).await?;
                        written += sizes.compressed_size;
                        done.increments.retain(|i| *i != p.partition_id);
                        done.bases.push(p.partition_id.clone());
                        chain.clear();
                    }
                    Err(e) => {
                        return Err(ch_error(format!(
                            "restore the piece {piece} to count its rows"
                        ))(e));
                    }
                }
            };
            entries.push(TableEntry {
                table: p.table,
                partition: p.partition_id,
                rows,
                bytes: sizes.total_size,
                piece,
                chain,
            });
        }
        tables.push(done);
    }

    let lowest: BTreeMap<(String, String), i64> = ch
        .query(&format!(
            "SELECT table, partition_id, min(min_block_number) {RECORD_PARTS}"
        ))
        .fetch_all::<(String, String, i64)>()
        .await
        .map_err(ch_error("read the partitions of system.parts again"))?
        .into_iter()
        .map(|(table, partition, low)| ((table, partition), low))
        .collect();
    hooks.reached(|&at| at == Point::Checked).await;
    let stays = |table: &str, partition: &str| {
        let key = (table.to_owned(), partition.to_owned());
        matches!((lowest.get(&key), tops.get(&key)), (Some(low), Some(top)) if low <= top)
    };
    entries.retain(|e| stays(&e.table, &e.partition));
    for done in &mut tables {
        done.bases.retain(|p| stays(&done.table, p));
        done.increments.retain(|p| stays(&done.table, p));
        let named = entries.iter().filter(|e| e.table == done.table).count();
        done.partitions = u64::try_from(named).unwrap_or(u64::MAX);
    }
    Ok(Copied {
        tables,
        entries,
        written,
    })
}

/// `count()` of each partition of `table` now. Only the choice of the piece reads it: a partition with the count of
/// its named entry and no new part is not copied again. It is never the `rows` of a new piece: a merge of repeat
/// rows (`events`, `sightings`, maintain's `OPTIMIZE ... FINAL`) or a lightweight `DELETE` of `prune` takes rows after
/// this read, and an insert of collect adds some.
async fn counts(store: &Store, table: &str) -> Result<BTreeMap<String, u64>, Error> {
    if !safe_segment(table) {
        return Err(failed(format!(
            "the table {table:?} has a name no folder can take"
        )));
    }
    let rows: Vec<(String, u64)> = store
        .clickhouse()
        .query(&format!(
            "SELECT _partition_id, count() FROM {table} GROUP BY _partition_id"
        ))
        .fetch_all()
        .await
        .map_err(ch_error(format!("count the rows of {table}")))?;
    Ok(rows.into_iter().collect())
}

/// The scratch table of `PieceReader` is dropped after its count, so no part of it waits for the disk as a part of
/// the record does. Measured on 26.8.59.11 for a piece of 4 small parts: the `RESTORE` of the data 0.85 to 2.0 s with
/// the settings of the record table, 0.02 s without.
const NO_FSYNC: &str = "fsync_after_insert = 0, fsync_part_directory = 0";

/// The comment of the scratch database of `PieceReader`: only a database with it is this command's.
const PIECE_MARK: &str = "bigbrotr backup run: the rows of one piece";

/// Reads the rows of a piece from the piece itself, by a restore of it with its chain into a scratch database,
/// `<record database>_piece`, which exists only while one piece is read: the empty table first, then its merges
/// stopped, then the data, as `backup verify` restores a partition. The count is what `RESTORE` gives, before any
/// merge of repeat rows (`events`, `sightings`) and without the rows that a lightweight `DELETE` hid. No other
/// source is exact: `system.backups` has no row count, and `count.txt` of a part counts the hidden rows too. A
/// database of the engine `Backup` on the piece gives the same count without a copy, but ClickHouse keeps a storage
/// policy with the opened piece, its chain and their S3 clients for each one until it restarts (#1772: 1.1 MiB per
/// backup of the chain, measured on 26.8.59.11), so no run opens one. The cost, measured:
/// docs/spec/deploy.md#backup, "The rows of a piece".
struct PieceReader {
    record: String,
    /// The bulk ids of `record`: of each `BACKUP` and `RESTORE` of the run.
    ids: Ids,
    database: String,
    /// The history guard of the room check before each restore.
    disk_free_min: DiskFreeMin,
}

impl PieceReader {
    /// Drops the database that a killed run left: it has the comment `PIECE_MARK`. A database of that name without
    /// it is not this command's and is never dropped: the run stops before its first write. The drop waits for a
    /// `RESTORE` of the killed run that ClickHouse still runs (measured on 26.8.59.11).
    async fn open(store: &Store, disk_free_min: DiskFreeMin) -> Result<PieceReader, Error> {
        let ch = store.clickhouse();
        let record: String = ch
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the name of the database"))?;
        if !safe_segment(&record) {
            return Err(failed(format!(
                "the database {record:?} has a name no piece reader can take; nothing was written"
            )));
        }
        let reader = PieceReader {
            database: format!("{record}_piece"),
            ids: Ids::new(&record),
            record,
            disk_free_min,
        };
        let comment: Option<String> = ch
            .query("SELECT comment FROM system.databases WHERE name = ?")
            .bind(&reader.database)
            .fetch_optional()
            .await
            .map_err(ch_error("read system.databases"))?;
        match comment.as_deref() {
            None => {}
            Some(PIECE_MARK) => reader.drop_scratch(store).await?,
            Some(_) => {
                let database = &reader.database;
                return Err(Error::BackupFailed {
                    detail: format!(
                        "the database {database} exists and backup run did not make it: backup run restores each \
                         piece into a database of that name and does not drop one it did not make; nothing was written"
                    ),
                    fix: format!(
                        "rename or drop the database {database} as the admin user, then run it again"
                    ),
                });
            }
        }
        Ok(reader)
    }

    /// `count()` of `table` in the piece at `piece`, which this run wrote, of `bytes` with its chain; the inner error
    /// is what ClickHouse said when the piece did not restore with its chain. The scratch database goes in both cases.
    /// The restore takes up to `bytes` on the disk of the record until the drop, so it starts only while free space
    /// minus `bytes` stays above the history guard, as a verify step (docs/spec/deploy.md#backup-verify, step 4);
    /// else the run stops before it, exit 1. A restore that fails anyway (a damaged chain, or room that other writes
    /// took meanwhile) takes the path of a damaged chain, and the room is asked again before the read of the new base.
    /// A cancelled restore (`bulk::cancel`) is the outer error: the run stops there.
    async fn rows(
        &self,
        store: &Store,
        target: &Target,
        table: &str,
        piece: &str,
        bytes: u64,
        hooks: &mut Hooks<'_, Point>,
    ) -> Result<Result<u64, clickhouse::error::Error>, Error> {
        if let Some(wait) = space(store, bytes, self.disk_free_min).await? {
            return Err(Error::BackupFailed {
                detail: format!(
                    "backup run stops before it restores the piece {piece} to read its rows: the restore {wait}"
                ),
                fix: "free space on the disk of the ClickHouse data (bigbrotr status disk), then bigbrotr \
                      backup run"
                    .to_owned(),
            });
        }
        let ch = store.clickhouse();
        let at = || ch_error(format!("count the rows of the piece {piece}"));
        ch.query(&format!(
            "CREATE DATABASE `{}` COMMENT '{PIECE_MARK}'",
            self.database
        ))
        .execute()
        .await
        .map_err(at())?;
        let source = format!("`{}`.`{table}`", self.record);
        let into = format!("`{}`.`{table}`", self.database);
        let from = target.clickhouse(piece);
        let restore = async {
            for sql in [
                format!("RESTORE TABLE {source} AS {into} FROM {from} SETTINGS structure_only = 1"),
                format!("ALTER TABLE {into} MODIFY SETTING {NO_FSYNC}"),
                format!("SYSTEM STOP MERGES {into}"),
                // The table differs from the one in the piece by the two settings only.
                format!(
                    "RESTORE TABLE {source} AS {into} FROM {from} SETTINGS allow_different_table_def = 1"
                ),
            ] {
                let query = ch.query(&sql);
                let query = if sql.starts_with("RESTORE") {
                    self.ids.tag(query, "restore")
                } else {
                    query
                };
                query.execute().await?;
            }
            Ok(())
        };
        if let Err(e) = restore.await {
            self.drop_scratch(store).await?;
            // A cancel is no damage of the chain: the run stops, and starts no new base after it.
            if bulk::cancelled(&e) {
                return Err(ch_error(format!(
                    "restore the piece {piece} to count its rows"
                ))(e));
            }
            return Ok(Err(e));
        }
        hooks
            .reached(|at| matches!(at, Point::Restored(t) if *t == table))
            .await;
        let rows = ch
            .query(&format!("SELECT count() FROM {into}"))
            .fetch_one()
            .await;
        self.drop_scratch(store).await?;
        rows.map(Ok).map_err(at())
    }

    async fn drop_scratch(&self, store: &Store) -> Result<(), Error> {
        store
            .clickhouse()
            .query(&format!(
                "DROP DATABASE IF EXISTS `{}` SYNC {NO_DROP_LIMIT}",
                self.database
            ))
            .execute()
            .await
            .map_err(ch_error(format!("drop the database {}", self.database)))
    }
}

/// The sizes of one `BACKUP` as `system.backups` gives them.
#[derive(Clone, Copy, Debug, Default, clickhouse::Row, Deserialize)]
struct Sizes {
    /// Every file that a restore of the piece reads, the files of its base included: the bytes of the partition.
    total_size: u64,
    /// The bytes that this `BACKUP` wrote at the target.
    compressed_size: u64,
}

/// One `BACKUP` of the partition `p` to `piece`, chained on `base`, with a bulk id (`ids`), so maintain can cancel it.
async fn backup_piece(
    store: &Store,
    target: &Target,
    ids: &Ids,
    p: &Partition,
    piece: &str,
    base: Option<&str>,
) -> Result<Sizes, Error> {
    let settings = base.map_or_else(String::new, |b| {
        format!(" SETTINGS base_backup = {}", target.clickhouse(b))
    });
    let at = || {
        ch_error(format!(
            "BACKUP of {} partition {}",
            p.table, p.partition_id
        ))
    };
    let destination = target.clickhouse(piece);
    let ch = store.clickhouse();
    ids.tag(
        ch.query(&format!(
            "BACKUP TABLE {} PARTITION ID '{}' TO {destination}{settings}",
            p.table, p.partition_id
        )),
        "backup",
    )
    .execute()
    .await
    .map_err(at())?;
    // The piece folder holds the backup id of this run, so the newest created row of its name is this `BACKUP`.
    ch.query(
        "SELECT total_size, compressed_size FROM system.backups WHERE name = ? AND status = 'BACKUP_CREATED' \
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
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        O_NONBLOCK, SAME_FS_SLACK, Target, credentials_in, env_lines, one_file_system,
        open_nonblocking, read_checked, read_env,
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
        let (why, fix) = ("why", "fix");
        assert!(read_checked(&regular, &checked, why, fix).unwrap() == right);
        let fifo = dir.join("fifo");
        mkfifo(&fifo);
        for swapped in [fifo.as_path(), Path::new("/dev/null")] {
            let e = read_checked(swapped, &checked, why, fix).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "{} is not a regular file, so why; nothing was written",
                    swapped.display()
                )
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property (hostile; review of #1882): `.env` is copied only when it is a regular file, as the checked file is. A
    // FIFO is never opened: a writer that waits on it still waits after the read, so with no writer the read could not
    // have waited either; a device is refused too. Each refusal is exit 2 and names the path. A missing `.env` is no
    // file to copy, and a regular one gives its bytes. Before the fix the read opened the FIFO and copied the bytes of
    // its writer. Source of truth: the file types made here, and fifo(7): the open of the writer returns only once a
    // reader opens the FIFO.
    #[test]
    fn env_only_a_regular_file() {
        let dir = folder("env");
        let path = dir.join(".env");
        assert!(read_env(&path).unwrap().is_none());
        mkfifo(&path);
        let later = b"BIGBROTR_DATA=./later\n";
        let writer = std::thread::spawn({
            let path = path.clone();
            move || std::fs::write(path, later)
        });
        for refused in [path.as_path(), Path::new("/dev/null")] {
            let e = read_env(refused).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{e}");
            assert_eq!(
                e.to_string(),
                format!(
                    "{} is not a regular file, so its lines cannot be copied; nothing was written",
                    refused.display()
                )
            );
        }
        let mut waited = Vec::new();
        std::fs::File::open(&path)
            .unwrap()
            .read_to_end(&mut waited)
            .unwrap();
        assert!(waited == later, "the writer still waits");
        writer.join().unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        let lines = b"BIGBROTR_DATA=./data\n";
        file(&dir, ".env", lines, 0o600);
        assert_eq!(read_env(&path).unwrap().as_deref(), Some(&lines[..]));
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

    // Property: the copy of .env holds the operator's lines and none of the block that config env writes. Source of
    // truth: the example .env of docs/spec/deploy.md#compose.
    #[test]
    fn env_lines_skip_the_generated_block() {
        let text = "BIGBROTR_DATA=./data\n# >>> bigbrotr config env · generated · do not edit between these lines\n\
                    BIGBROTR_MEM_COLLECT=1\n# <<< bigbrotr config env\nBIGBROTR_BACKUP_URL=s3://b/p\n";
        assert_eq!(
            env_lines(text),
            "BIGBROTR_DATA=./data\nBIGBROTR_BACKUP_URL=s3://b/p\n"
        );
    }
}
