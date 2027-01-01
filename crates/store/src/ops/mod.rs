//! The operations commands of lane store-ops: compaction, prune, the repair, `doctor` (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod bulk;
pub mod check_day;
pub mod compact;
pub mod doctor;
pub mod large;
pub mod page;
pub mod progress;
pub mod prune;
pub mod rebuild;
pub mod repair;
pub mod stop;
pub mod text_index;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use bigbrotr_core::doc::{Document, SetupGap, schema_of};
use serde::Serialize;

use self::stop::Stop;
use crate::disk::DiskFreeMin;
use crate::locator::Locator;
use crate::migrations::{self, Mode};
use crate::pg::Again;
use crate::{Error, Store, applied, interrupt, pg_error};

pub use crate::locator::LOCATORS;

/// The locators that a whole rebuild makes from `events`, the first one first when several need it, as after a restore:
/// an id that `ids` has says that its event is in its lists.
pub const REBUILT: [Locator; 6] = [
    Locator::Lists,
    Locator::Ids,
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
/// found no error: `[resources] disk_free_min` and `backups`, and the ClickHouse share of its `memory`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub disk_free_min: DiskFreeMin,
    /// `[resources] backups`: so many nights can be brought back.
    pub nights: u32,
    /// The ClickHouse share of `[resources] memory` in bytes (docs/spec/config.md#shares): `doctor` reads the record
    /// checks with half of it as their memory limit, at most 8 GB (docs/spec/data.md#write-chain).
    pub clickhouse_share: u64,
}

/// What a command needs from outside the store: the configuration file with its `[resources] disk_free_min` and its
/// ClickHouse share. A database command does not read the configuration
/// file: the app that has read and checked it sets `config`. clap fills it with `Default`: the environment of the
/// process, and no `config`, so a command that needs it and was not given it never guesses a `disk_free_min` that
/// differs from the file collect runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// `None`: the app did not read the file, or it did not pass the check. `doctor` then shows no guards and reads the record checks with a memory limit of 8 GB.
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
    /// The folder of the secret files: `BIGBROTR_SECRETS_DIR`, by default `/run/secrets` (docs/spec/deploy.md#secrets).
    pub secrets: PathBuf,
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
            secrets: std::env::var_os("BIGBROTR_SECRETS_DIR")
                .map_or_else(|| PathBuf::from("/run/secrets"), PathBuf::from),
        }
    }
}

#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {
    /// The record: a full check that it is whole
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
    /// Delete data by month, import, kinds, author, id
    Prune(prune::Args),
}

/// The document of each operations command, one variant per command; it serializes as that document.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OpsReport {
    Doctor(Box<doctor::DoctorDoc>),
    Prune(Box<prune::PruneDoc>),
}

/// The caller of a command that runs long takes here what a stop of it leaves, to print it before the work starts
/// (docs/spec/cli.md#output).
pub type Begin<'a> = &'a mut (dyn FnMut(&Stop) + Send);

impl OpsCmd {
    /// The document types of these commands, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[
        Document {
            name: "doctor",
            major: 1,
            schema: schema_of::<doctor::DoctorDoc>,
        },
        Document {
            name: "prune",
            major: 1,
            schema: schema_of::<prune::PruneDoc>,
        },
    ];

    /// The command for a caller that prints no plan.
    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        self.run_with(store, &mut |_| {}).await
    }

    /// Each command first opens the PostgreSQL connection of the store again when it ended (`open_postgres`); each but
    /// `doctor`, which reports the schema itself, then reads the ledgers. `begin` gets the plan of a command that runs long;
    /// Ctrl-C ends such a command with `Error::Interrupted`.
    pub async fn run_with(self, store: &Store, begin: Begin<'_>) -> Result<OpsReport, Error> {
        open_postgres(store).await?;
        if !matches!(self, OpsCmd::Doctor { .. }) {
            unmigrated(store).await?;
        }
        match self {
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
                        begin(stop);
                    }
                    // Boxed: it alone makes the future of each command too large (`clippy::large_futures`).
                    Box::pin(doctor::run(store, full, &facts)).await
                })
                .await?;
                doc.ok &= !strict || doc.summary.warn == 0;
                doc.stop = stop;
                Ok(OpsReport::Doctor(Box::new(doc)))
            }
            OpsCmd::Prune(args) => {
                let doc = prune::run(store, args).await?;
                Ok(OpsReport::Prune(Box::new(doc)))
            }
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
            OpsReport::Doctor(d) => d.ok,
            OpsReport::Prune(p) => p.ok,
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
    /// point, where a `Kill` does nothing.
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
