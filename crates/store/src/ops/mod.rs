//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod backup;
pub mod bulk;
pub mod compact;
pub mod doctor;
pub mod large;
pub mod page;
pub mod progress;
pub mod prune;
mod publication;
pub mod rebuild;
pub mod reconcile;
pub mod repair;
pub mod restore;
pub mod scrub;
pub mod stop;
pub mod text_index;
pub mod view_tables;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use bigbrotr_core::doc::{Document, SetupGap, schema_of};
use serde::Serialize;

use self::backup::target::Target;
use self::stop::Stop;
use crate::disk::DiskFreeMin;
use crate::migrations::{self, Mode};
use crate::pg::Again;
use crate::pg::rows::marked_day::Locator;
use crate::{Error, Store, applied, interrupt, pg_error};

pub use crate::pg::rows::marked_day::LOCATORS;

/// The locators that a whole rebuild makes from `events`, the first one first when several need it: `LOCATORS`, then
/// `by_arrival`.
pub const REBUILT: [Locator; 5] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
    Locator::ByArrival,
];

/// The one way to apply a change of `bigbrotr.toml`, of `.env` or of the secret files (docs/spec/config.md#reload).
pub const APPLY: &str = "bigbrotr config env && docker compose up -d";

/// `APPLY` as the steps of a document.
pub fn apply_steps() -> Vec<String> {
    APPLY.split(" && ").map(str::to_owned).collect()
}

/// The configuration file of `-c` (docs/spec/cli.md, global options) that the app read and whose check (`config check`)
/// found no error (docs/spec/deploy.md#backup): `[resources] disk_free_min` and `backups`, and the ClickHouse share of
/// its `memory`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub disk_free_min: DiskFreeMin,
    /// `[resources] backups`: the days that a backup is kept.
    pub backup_days: u32,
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
    /// `None`: the app did not read the file, or it did not pass the check. `backup verify` then refuses; `doctor` shows no guards and reads the record checks with a memory limit of 8 GB.
    pub config: Option<Box<Checked>>,
    /// The file of `-c` for the `config` line of `doctor`; `None`: the app did not read it, or it is not there.
    pub file: Option<Box<applied::File>>,
    /// Serve answers without a token and nothing stands in front of it (docs/spec/security.md#public-mode), as the app
    /// reads it from the file and `.env`: a warning of `doctor`.
    pub public_without_proxy: bool,
    /// The open setup gaps as the app reads them (docs/spec/deploy.md#setup-gaps), for the `setup` line of `doctor`;
    /// `None`: the app did not read them.
    pub setup: Option<Vec<SetupGap>>,
    /// The bind folders that another uid owns, as findings of `doctor`: the app reads the install folder.
    pub folders: Vec<doctor::WrongFolder>,
    /// The version of the Compose plugin of the host, for `doctor`; `None`: the app does not know it.
    pub compose: Option<Box<str>>,
    /// `None` or empty: no target, a setup gap (docs/spec/deploy.md#backup). Compose gives an empty variable for a
    /// line that `.env` does not have.
    pub backup_url: Option<String>,
    /// The S3 credentials file: `BIGBROTR_BACKUP_CREDENTIALS_FILE`, by default `/run/secrets/backup_credentials`.
    pub credentials: PathBuf,
    /// The folder with the copies of the files of the installation, which a backup holds: that of the container of
    /// maintain where it exists, else the one of the install folder (docs/spec/deploy.md#install-files).
    pub copies: PathBuf,
    /// The folder of the secret files `ch_<user>`: `BIGBROTR_SECRETS_DIR`, by default `/run/secrets`
    /// (docs/spec/deploy.md#secrets).
    pub secrets: PathBuf,
    /// The SQL users whose passwords the user step of `restore` sets: `migrations::users::USERS`.
    pub users: Vec<String>,
    /// `bigbrotr.toml.restored` in the working folder: the install folder in the `cli` container, beside
    /// `bigbrotr.toml` (docs/spec/deploy.md#compose, `working_dir`).
    pub restored: PathBuf,
    /// A daily job of maintain runs the command, no person.
    pub daily: bool,
}

impl Default for Facts {
    fn default() -> Facts {
        Facts {
            config: None,
            file: None,
            public_without_proxy: false,
            setup: None,
            folders: Vec::new(),
            compose: None,
            backup_url: std::env::var("BIGBROTR_BACKUP_URL").ok(),
            credentials: backup::credentials_file(),
            copies: Some(PathBuf::from(backup::COPIES_MOUNTED))
                .filter(|folder| folder.is_dir())
                .unwrap_or_else(|| PathBuf::from(backup::COPIES)),
            secrets: std::env::var_os("BIGBROTR_SECRETS_DIR")
                .map_or_else(|| PathBuf::from("/run/secrets"), PathBuf::from),
            users: migrations::users::USERS.map(str::to_owned).to_vec(),
            restored: PathBuf::from("bigbrotr.toml.restored"),
            daily: false,
        }
    }
}

impl Facts {
    fn backup_url(&self) -> Option<&str> {
        self.backup_url.as_deref().filter(|url| !url.is_empty())
    }

    /// The target of `backup_url`, with the S3 credentials of `credentials`; no target is a refusal.
    pub fn target(&self) -> Result<Target, Error> {
        let url = self.backup_url().ok_or(Error::NoBackupTarget)?;
        Target::parse(url, || backup::credentials_in(&self.credentials))
    }

    /// The target of `--from`, else of `backup_url`. `--from` names the target of a new host before `.env` does
    /// (docs/spec/cli.md#backup). Once `.env` names one, that is the target of the host: maintain backs up to it and
    /// writes it into the one collection `bb_backup` of the host before each backup. So another `--from` is refused. A
    /// `file://` target is the folder that `config env` mounts at `/backups` from `BIGBROTR_BACKUP_URL`, never the
    /// folder of a flag: with no `BIGBROTR_BACKUP_URL`, `--from` takes `s3://` only.
    pub fn target_from(&self, from: Option<&str>) -> Result<Target, Error> {
        let Some(url) = from else {
            return self.target();
        };
        let refused = |reason: &str, fix: &str| Error::BackupRefused {
            reason: reason.to_owned(),
            fix: fix.to_owned(),
        };
        match self.backup_url() {
            Some(set) if set == url => self.target(),
            Some(_) => Err(refused(
                "--from names another target than BIGBROTR_BACKUP_URL: every backup and restore of this host goes \
                 through the one ClickHouse collection bb_backup, and another target in it would move a backup that \
                 runs now",
                "leave out --from: the command reads BIGBROTR_BACKUP_URL; for another target, set \
                 BIGBROTR_BACKUP_URL to it in .env, then bigbrotr config env",
            )),
            None if url.starts_with("file://") => Err(refused(
                "--from takes an s3:// target: a file:// target is the folder that bigbrotr config env mounts at \
                 /backups from BIGBROTR_BACKUP_URL",
                "set BIGBROTR_BACKUP_URL to the file:// target in .env, then bigbrotr config env",
            )),
            // A refusal names the flag that gave the URL.
            None => {
                Target::parse(url, || backup::credentials_in(&self.credentials)).map_err(
                    |e| match e {
                        Error::BackupRefused { reason, fix } => Error::BackupRefused {
                            reason: reason.replace("BIGBROTR_BACKUP_URL", "--from"),
                            fix: fix.replace("BIGBROTR_BACKUP_URL in .env", "--from"),
                        },
                        other => other,
                    },
                )
            }
        }
    }

    /// The checked configuration file, or the refusal of a command that needs its `disk_free_min` (exit 2). The
    /// reason names both causes of `None`: the store cannot tell them apart (review of #1813).
    pub fn config(&self, command: &str) -> Result<&Checked, Error> {
        self.config.as_deref().ok_or_else(|| Error::BackupRefused {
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
    /// The backups of this installation
    #[command(subcommand)]
    Backup(backup::BackupCmd),
    /// The record: a full check that it is whole and backed up
    Doctor {
        /// Read every insert day of the record again, in place of the stored checks of the closed days
        #[arg(long)]
        full: bool,
        /// Exit 3 when a warning is found, as on a problem
        #[arg(long)]
        strict: bool,
        /// Print one JSON document for a bug report: doctor, status, status census and config check, with no secret and
        /// no relay URL
        // The binary makes it: the documents of the other commands are not of this crate.
        #[arg(long)]
        report: bool,
        /// Measure the disk and the processor of this host too, in 2 to 10 seconds, against what the relays need
        // The binary measures it after the checks: the need comes from its configuration file.
        #[arg(long)]
        probe: bool,
        #[arg(skip)]
        facts: Facts,
    },
    /// Rebuild cursors and identities from the record
    Reconcile,
    /// Compute ids and verify signatures of stored events again
    Scrub {
        /// Check N random events instead of every one
        // A sample of 0 checks nothing and would print ok: usage, exit 2.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        sample: Option<u64>,
    },
    /// Delete data by month, import, provenance, kinds, author, id
    Prune(prune::Args),
    /// Restore a backup into empty engines
    // Boxed: its options and `Facts` make it the largest command, and `StoreCmd` holds `OpsCmd` inline.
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
    Prune(Box<prune::PruneDoc>),
    RestorePlan(Box<restore::PlanDoc>),
    Restore(Box<restore::RestoreDoc>),
}

/// What a command says before its first step. One that runs long gives its plan, whose last line is `stop`
/// (docs/spec/cli.md#output).
#[derive(Debug)]
pub enum Plan {
    /// Of `restore`: the plan of `restore --dry-run`, with its `stop`.
    Restore(Box<restore::PlanDoc>),
    /// Of a command whose one choice is on its command line.
    Stop(Stop),
    /// Of `backup run` that found a backup of this minute: its own starts at this time, unix seconds.
    NextMinute(i64),
    /// Of `backup run` that waits for a late live before a step, the first time (docs/spec/flow.md#jobs-wait).
    AfterLive,
}

/// The caller of a command takes its plan here, to print it before the work starts.
pub type Begin<'a> = &'a mut (dyn FnMut(&Plan) + Send);

impl OpsCmd {
    /// The document types of these commands, and the files at a backup target, `BACKUP.json` (`backup`), `PROOF.json`
    /// (`backup.proof`) and `INSTALLATION.json` (`backup.installation`), for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[
        Document {
            name: "backup",
            major: 1,
            schema: schema_of::<backup::manifest::Manifest>,
        },
        Document {
            name: "backup.installation",
            major: 1,
            schema: schema_of::<backup::owner::OwnerDoc>,
        },
        Document {
            name: "backup.proof",
            major: 1,
            schema: schema_of::<backup::proof::ProofDoc>,
        },
        Document {
            name: "backup.run",
            major: 1,
            schema: schema_of::<backup::RunDoc>,
        },
        Document {
            name: "backup.verify",
            major: 1,
            schema: schema_of::<backup::verify::VerifyDoc>,
        },
        Document {
            name: "backups",
            major: 1,
            schema: schema_of::<backup::list::ListDoc>,
        },
        Document {
            name: "doctor",
            major: 1,
            schema: schema_of::<doctor::DoctorDoc>,
        },
        Document {
            name: "reconcile",
            major: 1,
            schema: schema_of::<reconcile::ReconcileDoc>,
        },
        Document {
            name: "scrub",
            major: 1,
            schema: schema_of::<scrub::ScrubDoc>,
        },
        Document {
            name: "prune",
            major: 1,
            schema: schema_of::<prune::PruneDoc>,
        },
        Document {
            name: "restore",
            major: 1,
            schema: schema_of::<restore::RestoreDoc>,
        },
        Document {
            name: "restore.plan",
            major: 1,
            schema: schema_of::<restore::PlanDoc>,
        },
    ];

    /// The command for a caller that prints no plan.
    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        self.run_with(store, &mut |_| {}).await
    }

    /// Each command first opens the PostgreSQL connection of the store again when it ended (`open_postgres`); each but
    /// `doctor`, which reports the schema itself, and `restore` and `backup list`, which run on the empty engines of a
    /// new host (docs/spec/deploy.md#restore, step 6), then reads the ledgers. `begin` gets the plan of a command that
    /// runs long; Ctrl-C ends such a command with `Error::Interrupted`.
    pub async fn run_with(self, store: &Store, begin: Begin<'_>) -> Result<OpsReport, Error> {
        open_postgres(store).await?;
        if !matches!(
            self,
            OpsCmd::Doctor { .. }
                | OpsCmd::Restore(_)
                | OpsCmd::Backup(backup::BackupCmd::List { .. })
        ) {
            unmigrated(store).await?;
        }
        match self {
            OpsCmd::Backup(cmd) => cmd.run(store, begin).await.map(OpsReport::Backup),
            OpsCmd::Doctor {
                full,
                strict,
                report: _,
                probe: _,
                facts,
            } => {
                let stop = full.then(Stop::read_only);
                let mut doc = read_only("doctor", async {
                    if let Some(stop) = &stop {
                        begin(&Plan::Stop(stop.clone()));
                    }
                    // Boxed: it alone makes the future of each command too large (`clippy::large_futures`).
                    Box::pin(doctor::run(store, full, &facts)).await
                })
                .await?;
                doc.ok &= !strict || doc.summary.warn == 0;
                doc.stop = stop;
                Ok(OpsReport::Doctor(Box::new(doc)))
            }
            OpsCmd::Reconcile => reconcile::run(store).await.map(OpsReport::Reconcile),
            OpsCmd::Scrub { sample } => {
                let stop = Stop::read_only();
                let mut doc = read_only("scrub", async {
                    begin(&Plan::Stop(stop.clone()));
                    scrub::run(store, sample).await
                })
                .await?;
                doc.stop = Some(stop);
                Ok(OpsReport::Scrub(doc))
            }
            OpsCmd::Prune(args) => {
                let doc = prune::run(store, args).await?;
                Ok(OpsReport::Prune(Box::new(doc)))
            }
            OpsCmd::Restore(args) => args.run(store, begin).await,
        }
    }
}

/// `work` of a command that writes nothing, until Ctrl-C.
async fn read_only<T>(
    command: &str,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    interrupt::until(interrupt::ctrl_c(), work)
        .await
        .unwrap_or_else(|| {
            Err(Error::Interrupted {
                done: format!(
                    "{command} stopped before its end: it writes nothing, so nothing was changed"
                ),
                fix: "run it again".to_owned(),
            })
        })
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
            OpsReport::RestorePlan(p) => p.ok,
            OpsReport::Restore(r) => r.ok,
        };
        if ok { 0 } else { 3 }
    }
}

/// What a test changes in a run of an operations command: the bound of its wait, and a halt at a point `P` of its
/// steps. A release run passes `Hooks::default()`; only the testkit entries of the commands build another.
pub struct Hooks<'a, P> {
    /// In place of the bound of the command's wait: doctor's wait for the epoch in flight, prune's wait for the writer
    /// of collect to stop, compaction's wait for the parts that a rewrite replaced, the wait of a backup for the next
    /// minute.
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
/// (docs/spec/data.md#migrations). A command that a person started holds no schema lock, so one that writes statistics asks
/// again under the lock that `migrate` takes too.
pub async fn unmigrated(store: &Store) -> Result<(), Error> {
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

/// A `FINAL` read merges inside each partition only, as the scan views do (docs/spec/data.md#exact-counts).
pub(crate) const PER_PARTITION: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

/// The insert days with provenance `off` for any part of the day, as a subquery of `ins` values: collect writes no
/// sighting then, so `events_without_sighting` of `doctor` leaves their bodies out and `restore` removes none of them
/// (docs/spec/data.md#write-chain). Each `config_log` row starts a period that ends at the next row; the last one has no
/// end and holds every insert day from its start (`ins` is a `UInt16`: day 65,535 at most). A day is `off` when an `off`
/// period starts before the day ends and ends after the day starts: days `floor(start)` to `ceil(stop) - 1`. Rows of the
/// same instant are ordered by their provenance as well, so each read gives the same days. The column is `off`.
const OFF_DAYS: &str = "SELECT toUInt16(arrayJoin(range(intDiv(greatest(start, 0), 86400000), \
       least(intDiv(greatest(stop, 0) + 86399999, 86400000), 65536)))) AS off \
     FROM (SELECT toUnixTimestamp64Milli(at) AS start, provenance, \
       leadInFrame(toUnixTimestamp64Milli(at), 1, toInt64(65536) * 86400000) \
         OVER (ORDER BY at, provenance ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) AS stop \
       FROM config_log) \
     WHERE provenance = 'off'";

/// The bodies that have a sighting by their insert day and their month, as a filter of `events`: collect writes none on
/// a day of `OFF_DAYS`, and `prune --provenance` removed those of its months (docs/spec/data.md#write-chain). The ones
/// that `prune --import` kept with none all the same are in `prune_kept` (`prune::kept`).
fn sighted() -> String {
    format!(
        "ins NOT IN ({OFF_DAYS}) AND _partition_id NOT IN ( \
           SELECT toString(arrayJoin(JSONExtract(arg, 'Array(UInt32)'))) FROM prune_log FINAL \
           WHERE what = 'provenance')"
    )
}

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

const TENTH_OF_A_GB: u64 = 100_000_000;

/// `3,190.0 GB`: bytes in GB of 10^9 with one decimal, as `doctor` and `prune` print a disk size.
fn gigabytes(bytes: u64) -> String {
    let tenths = bytes / TENTH_OF_A_GB;
    format!("{}.{} GB", thousands(tenths / 10), tenths % 10)
}

/// `gigabytes` rounded up, for what a command needs and what to free: beside free space rounded down, a refusal never
/// reads as if there were room.
fn gigabytes_up(bytes: u64) -> String {
    gigabytes(bytes.div_ceil(TENTH_OF_A_GB).saturating_mul(TENTH_OF_A_GB))
}

#[cfg(test)]
mod tests {
    use super::{gigabytes, gigabytes_up, thousands};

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

    // Property: an amount to free is never less than what lacks, so no refusal asks for 0.0 GB. Source of truth: the
    // sums done here by hand.
    #[test]
    fn an_amount_to_free_is_rounded_up() {
        assert_eq!(gigabytes_up(1), "0.1 GB");
        assert_eq!(gigabytes_up(100_000_000), "0.1 GB");
        assert_eq!(gigabytes_up(12_370_000_000), "12.4 GB");
    }
}
