//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod backup;
pub mod bulk;
pub mod compact;
pub mod doctor;
pub mod progress;
pub mod prune;
pub mod rebuild;
pub mod reconcile;
pub mod repair;
pub mod restore;
pub mod scrub;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use bigbrotr_core::doc::Document;
use serde::Serialize;
use tokio_postgres::GenericClient;

use self::backup::target::Target;
use crate::disk::DiskFreeMin;
use crate::migrations::{self, Mode};
use crate::pg::Again;
use crate::pg::rows::marked_day::Locator;
use crate::{Error, Store, pg_error};

/// The locators that the chain writes, that a mark names and that `maintain rebuild` rebuilds
/// (docs/spec/data.md#locators). `by_arrival` (v0.4) is never marked: it is written with the bodies.
pub const LOCATORS: [Locator; 4] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// The configuration file of `-c` (docs/spec/cli.md, global options) that the app read and whose check (`config check`)
/// found no error other than the refusal of collect of this build (`this-build`; docs/spec/deploy.md#backup): its path,
/// its `[resources] disk_free_min` and the ClickHouse share of its `memory`. One value, so `backup run` copies the file
/// whose `disk_free_min` it runs with: the `BIGBROTR_CONFIG` of the process names another file when `-c` is given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub path: PathBuf,
    pub disk_free_min: DiskFreeMin,
    /// The ClickHouse share of `[resources] memory` in bytes (docs/spec/config.md#shares): `doctor` reads the record
    /// checks with half of it as their memory limit, at most 8 GB (docs/spec/data.md#write-chain).
    pub clickhouse_share: u64,
}

/// What a command needs from outside the store: the configuration file with its `[resources] disk_free_min` and its
/// ClickHouse share, the backup target `BIGBROTR_BACKUP_URL` and its credentials file, and for `restore` the secret
/// files, the SQL users and the path of `bigbrotr.toml.restored`. A database command does not read the configuration
/// file: the app that has read and checked it sets `config`. clap fills it with `Default`: the environment of the
/// process, and no `config`, so a command that needs it and was not given it never guesses a `disk_free_min` that
/// differs from the file collect runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// `None`: the app did not read the file, or it did not pass the check. `backup run` and `backup verify` then
    /// refuse; `doctor` shows no guards and reads the record checks with a memory limit of 8 GB.
    pub config: Option<Checked>,
    /// `None`: no target, a setup gap (docs/spec/deploy.md#backup).
    pub backup_url: Option<String>,
    /// The S3 credentials file: `BIGBROTR_BACKUP_CREDENTIALS_FILE`, by default `/run/secrets/backup_credentials`.
    pub credentials: PathBuf,
    /// The folder of the secret files `ch_<user>`: `BIGBROTR_SECRETS_DIR`, by default `/run/secrets`
    /// (docs/spec/deploy.md#secrets).
    pub secrets: PathBuf,
    /// The SQL users whose passwords the user step of `restore` sets: `migrations::users::USERS`.
    pub users: Vec<String>,
    /// `bigbrotr.toml.restored` in the working folder: the install folder in the `cli` container, beside
    /// `bigbrotr.toml` (docs/spec/deploy.md#compose, `working_dir`).
    pub restored: PathBuf,
}

impl Default for Facts {
    fn default() -> Facts {
        Facts {
            config: None,
            backup_url: std::env::var("BIGBROTR_BACKUP_URL").ok(),
            credentials: backup::credentials_file(),
            secrets: std::env::var_os("BIGBROTR_SECRETS_DIR")
                .map_or_else(|| PathBuf::from("/run/secrets"), PathBuf::from),
            users: migrations::users::USERS.map(str::to_owned).to_vec(),
            restored: PathBuf::from("bigbrotr.toml.restored"),
        }
    }
}

impl Facts {
    /// The target of `backup_url`, with the S3 credentials of `credentials`; no target is a refusal.
    pub fn target(&self) -> Result<Target, Error> {
        let url = self.backup_url.as_deref().ok_or_else(|| Error::BackupRefused {
            reason: "no backup target: BIGBROTR_BACKUP_URL is not set".to_owned(),
            fix: "set BIGBROTR_BACKUP_URL in .env, then bigbrotr config env (docs/spec/deploy.md#backup)".to_owned(),
        })?;
        Target::parse(url, || backup::credentials_in(&self.credentials))
    }

    /// The checked configuration file, or the refusal of a command that needs its `disk_free_min` (exit 2). The
    /// reason names both causes of `None`: the store cannot tell them apart (review of #1813).
    pub fn config(&self, command: &str) -> Result<&Checked, Error> {
        self.config.as_ref().ok_or_else(|| Error::BackupRefused {
            reason: format!(
                "{command} needs disk_free_min of [resources], and the configuration file was not read or did not \
                 pass its check"
            ),
            fix: "run it with the file of this install: -c <file> or BIGBROTR_CONFIG; bigbrotr config check -c <file> \
                  names its errors"
                .to_owned(),
        })
    }
}

#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {
    /// run | verify | list
    #[command(subcommand)]
    Backup(backup::BackupCmd),
    /// Check engines, schema, data and the invariants of the record (docs/spec/cli.md#doctor)
    Doctor {
        /// Read every insert day of the record again, in place of the stored checks of the closed days
        #[arg(long)]
        full: bool,
        #[arg(skip)]
        facts: Facts,
    },
    /// Rebuild cursors and identities from the record
    Reconcile,
    /// Compute ids and verify signatures of stored events again (docs/spec/cli.md#short-commands)
    Scrub {
        /// Check N random events instead of every one
        // A sample of 0 checks nothing and would print ok: usage, exit 2.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        sample: Option<u64>,
    },
    /// Drop whole created_at months of the record (docs/spec/cli.md#prune)
    Prune(prune::Args),
    /// Restore a backup into empty engines (<id> · --list)
    // Boxed: three options and `Facts` make it the largest command, and `StoreCmd` holds `OpsCmd` inline.
    Restore(Box<restore::Args>),
}

/// The document of each operations command, one variant per command; it serializes as that document.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OpsReport {
    Backup(backup::Report),
    Doctor(Box<doctor::DoctorDoc>),
    Reconcile(reconcile::ReconcileDoc),
    Scrub(scrub::ScrubDoc),
    Prune(prune::PruneDoc),
    Restore(Box<restore::RestoreDoc>),
}

impl OpsCmd {
    /// The document types of these commands, and `BACKUP.json` (`backup`), the manifest that `backup run` writes at the
    /// target, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[
        Document {
            name: "backup",
            major: 1,
            schema: || schemars::schema_for!(backup::manifest::Manifest),
        },
        Document {
            name: "backup.run",
            major: 1,
            schema: || schemars::schema_for!(backup::RunDoc),
        },
        Document {
            name: "backup.verify",
            major: 1,
            schema: || schemars::schema_for!(backup::verify::VerifyDoc),
        },
        Document {
            name: "backup.list",
            major: 1,
            schema: || schemars::schema_for!(backup::list::ListDoc),
        },
        Document {
            name: "doctor",
            major: 1,
            schema: || schemars::schema_for!(doctor::DoctorDoc),
        },
        Document {
            name: "reconcile",
            major: 1,
            schema: || schemars::schema_for!(reconcile::ReconcileDoc),
        },
        Document {
            name: "scrub",
            major: 1,
            schema: || schemars::schema_for!(scrub::ScrubDoc),
        },
        Document {
            name: "prune",
            major: 1,
            schema: || schemars::schema_for!(prune::PruneDoc),
        },
        Document {
            name: "restore",
            major: 1,
            schema: || schemars::schema_for!(restore::RestoreDoc),
        },
    ];

    /// Each command first opens the PostgreSQL connection of the store again when it ended (`open_postgres`); each but
    /// `doctor`, which reports the schema itself, and `restore`, whose engines are empty on a new host, then reads the
    /// ledgers.
    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        open_postgres(store).await?;
        if !matches!(self, OpsCmd::Doctor { .. } | OpsCmd::Restore(_)) {
            unmigrated(store).await?;
        }
        match self {
            OpsCmd::Backup(cmd) => cmd.run(store).await.map(OpsReport::Backup),
            OpsCmd::Doctor { full, facts } => doctor::run(store, full, &facts)
                .await
                .map(|d| OpsReport::Doctor(Box::new(d))),
            OpsCmd::Reconcile => reconcile::run(store).await.map(OpsReport::Reconcile),
            OpsCmd::Scrub { sample } => scrub::run(store, sample).await.map(OpsReport::Scrub),
            OpsCmd::Prune(args) => prune::run(store, args).await.map(OpsReport::Prune),
            OpsCmd::Restore(args) => args.run(store).await,
        }
    }
}

impl OpsReport {
    /// docs/spec/cli.md#exit-codes: 3 when a check completed and found a problem, else 0.
    pub fn exit_code(&self) -> u8 {
        let ok = match self {
            OpsReport::Backup(b) => b.ok(),
            OpsReport::Doctor(d) => d.ok,
            // It repairs what the record proves and says what it did: 0 (docs/spec/cli.md#short-commands).
            OpsReport::Reconcile(_) => true,
            OpsReport::Scrub(s) => s.ok,
            OpsReport::Prune(p) => p.ok,
            OpsReport::Restore(r) => r.ok,
        };
        if ok { 0 } else { 3 }
    }
}

/// What a test changes in a run of an operations command: the bound of its wait, and a halt at a point `P` of its
/// steps. A release run passes `Hooks::default()`; only the testkit entries of the commands build another.
pub struct Hooks<'a, P> {
    /// In place of the bound of the command's wait: doctor's wait for the epoch in flight, prune's wait for the writer
    /// of collect to stop, compaction's wait for the parts that a rewrite replaced.
    pub bound: Option<Duration>,
    pub halt: Option<Halt<'a, P>>,
}

/// What a run does at a point of its steps.
pub enum Halt<'a, P> {
    /// Return there as a kill would: the lock goes with its session, a row stays as logged.
    Kill(P),
    /// Await the future once there, then go on: the test acts in the middle of a run.
    Await(P, Pin<Box<dyn Future<Output = ()> + Send + 'a>>),
}

impl<P> Default for Hooks<'_, P> {
    fn default() -> Self {
        Hooks {
            bound: None,
            halt: None,
        }
    }
}

impl<'a, P> Hooks<'a, P> {
    /// Awaits `then` once at `at`.
    pub fn awaiting(at: P, then: impl Future<Output = ()> + Send + 'a) -> Self {
        Hooks {
            bound: None,
            halt: Some(Halt::Await(at, Box::pin(then))),
        }
    }

    /// Stops at `at` as a kill would.
    pub fn killed(at: P) -> Self {
        Hooks {
            bound: None,
            halt: Some(Halt::Kill(at)),
        }
    }

    /// `bound` in place of the bound of the command's wait.
    pub fn bounded(bound: Duration) -> Self {
        Hooks {
            bound: Some(bound),
            halt: None,
        }
    }

    /// True when the run stops here as by a kill: `here` holds for the point of `Kill`. Awaits the future of `Await`
    /// once, the first time `here` holds for its point.
    pub(crate) async fn halted(&mut self, here: impl Fn(&P) -> bool) -> bool {
        if let Some(Halt::Kill(at)) = &self.halt {
            return here(at);
        }
        self.reached(here).await;
        false
    }

    /// Awaits the future of `Await` once, the first time `here` holds for its point: the hook of a command with no kill
    /// point (backup, verify), where a `Kill` does nothing.
    pub(crate) async fn reached(&mut self, here: impl Fn(&P) -> bool) {
        if matches!(&self.halt, Some(Halt::Await(at, _)) if here(at))
            && let Some(Halt::Await(_, then)) = self.halt.take()
        {
            then.await;
        }
    }
}

/// The two marks of a report line (docs/spec/cli.md#output): `✓` and `✗` on a terminal, `ok` and `error:` in a
/// pipe. The binary knows the terminal and the color, so it gives them.
#[derive(Clone, Copy, Debug)]
pub struct Marks<'a> {
    pub ok: &'a str,
    pub error: &'a str,
}

impl Marks<'static> {
    pub const PIPE: Self = Marks {
        ok: "ok",
        error: "error:",
    };
}

impl Marks<'_> {
    fn of(&self, good: bool) -> &str {
        if good { self.ok } else { self.error }
    }
}

/// The connection of the store, open. The statements of a command run on `Store::postgres`, the newest connection,
/// which never opens one: without this round trip a store that lives on (maintain, collect) would fail every command
/// after a restart of PostgreSQL until a call of the store itself opened a new one. Through `Store::postgres_run` it
/// opens a new connection when the newest has ended, so each entry of a command calls it first.
pub(crate) async fn open_postgres(store: &Store) -> Result<&tokio_postgres::Client, Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            pg.simple_query("SELECT 1")
                .await
                .map_err(pg_error("reach postgres"))?;
            Ok(pg)
        })
        .await
}

/// `Ok` when the ledgers hold every migration of this binary; else `Error::Behind` with the detail of each engine
/// behind it, the text of `doctor`. A ledger that differs or is newer is `Err`, as in every command
/// (docs/spec/data.md#migrations).
async fn unmigrated(store: &Store) -> Result<(), Error> {
    let pending = migrations::migrate(store, Mode::Check).await?;
    let details: Vec<String> = doctor::Schemas::of(&pending)
        .findings()
        .into_iter()
        .map(|f| f.detail)
        .collect();
    if details.is_empty() {
        Ok(())
    } else {
        Err(Error::Behind { details })
    }
}

/// Queues one `job` row of each name of `names` with `args` (JSON), unless one of that name is queued: a queued job has
/// not started, so it reads the record as it is when it runs. One statement, so it is whole or absent.
async fn queue(c: &impl GenericClient, names: &[String], args: &str) -> Result<(), Error> {
    if names.is_empty() {
        return Ok(());
    }
    c.execute(
        "INSERT INTO job (name, args, state) SELECT want.name, $2::text::jsonb, 'queued' \
         FROM unnest($1::text[]) AS want (name) \
         WHERE NOT EXISTS (SELECT 1 FROM job WHERE job.name = want.name AND state = 'queued')",
        &[&names, &args],
    )
    .await
    .map_err(pg_error("queue the rebuilds"))?;
    Ok(())
}

/// A `FINAL` read merges inside each partition only, as the scan views do (docs/spec/data.md#exact-counts).
pub(crate) const PER_PARTITION: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

/// The insert days with provenance `off` for any part of the day, as a subquery of `ins` values: collect writes no
/// sighting then, so `events_without_sighting` of `doctor` leaves their bodies out and `restore` removes none of them
/// (docs/spec/data.md#write-chain). Each `config_log` row starts a period that ends at the next row; the last one has no
/// end and holds every insert day from its start (`ins` is a `UInt16`: day 65,535 at most). A day is `off` when an `off`
/// period starts before the day ends and ends after the day starts: days `floor(start)` to `ceil(stop) - 1`. Rows of the
/// same instant are ordered by their provenance as well, so each read gives the same days.
const OFF_DAYS: &str = "SELECT toUInt16(arrayJoin(range(intDiv(greatest(start, 0), 86400000), \
       least(intDiv(greatest(stop, 0) + 86399999, 86400000), 65536)))) \
     FROM (SELECT toUnixTimestamp64Milli(at) AS start, provenance, \
       leadInFrame(toUnixTimestamp64Milli(at), 1, toInt64(65536) * 86400000) \
         OVER (ORDER BY at, provenance ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS stop \
       FROM config_log) \
     WHERE provenance = 'off'";

/// `12,345,678`: the exact count of a result (docs/spec/cli.md#output).
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `3,190.0 GB`: bytes in GB of 10^9 with one decimal, as `doctor` and `prune` print a disk size.
fn gigabytes(bytes: u64) -> String {
    let tenths = bytes / 100_000_000;
    format!("{}.{} GB", thousands(tenths / 10), tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::{gigabytes, thousands};

    // Property: groups of three digits from the right. Source of truth: the counts of docs/spec/cli.md#doctor.
    #[test]
    fn thousands_groups_three_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_712_408_113), "1,712,408,113");
        assert_eq!(gigabytes(3_190_000_000_000), "3,190.0 GB");
        assert_eq!(gigabytes(99_999_999), "0.0 GB");
    }
}
