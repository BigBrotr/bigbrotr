//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod backup;
pub mod compact;
pub mod doctor;
pub mod progress;
pub mod prune;
pub mod reconcile;
pub mod restore;
pub mod scrub;

use std::path::PathBuf;

use bigbrotr_core::doc::Document;
use serde::Serialize;

use self::backup::target::Target;
use crate::disk::DiskFreeMin;
use crate::migrations::{self, Mode};
use crate::{Error, Store};

/// What a command needs from outside the store: `[resources] disk_free_min` of the configuration file, the backup
/// target `BIGBROTR_BACKUP_URL` and its credentials file, and for `restore` the secret files, the SQL users and the
/// path of `bigbrotr.toml.restored`. A database command does not read the configuration file: the app that has read
/// it sets `disk_free_min`. clap fills it with `Default`: the environment of the process, and no `disk_free_min`, so a
/// command that needs it and was not given it never guesses one that differs from the file collect runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// `None`: the app did not read it. `backup verify` then refuses; `doctor` shows no guards.
    pub disk_free_min: Option<DiskFreeMin>,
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
            disk_free_min: None,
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

    /// `disk_free_min`, or the refusal of a command that needs it (exit 2).
    pub fn disk_free_min(&self, command: &str) -> Result<DiskFreeMin, Error> {
        self.disk_free_min.ok_or_else(|| Error::BackupRefused {
            reason: format!(
                "{command} needs disk_free_min of [resources], and the configuration file was not read"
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
    Restore(restore::Args),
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
    /// The document types of these commands, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[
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

    /// Each command but `doctor`, which reports the schema itself, and `restore`, whose engines are empty on a new
    /// host, first reads the ledgers.
    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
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

    /// The text for people, rendered from the document and the marks alone.
    pub fn render(&self, marks: Marks) -> String {
        match self {
            OpsReport::Backup(b) => b.render(marks),
            OpsReport::Doctor(d) => d.render(marks),
            OpsReport::Reconcile(r) => r.text(),
            OpsReport::Scrub(s) => s.render(marks),
            OpsReport::Prune(p) => p.render(marks),
            OpsReport::Restore(r) => r.render(marks),
        }
    }

    /// The text in a pipe. The binary calls `render` with the marks of its `Style` to print the terminal form.
    pub fn text(&self) -> String {
        self.render(Marks::PIPE)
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

/// A `FINAL` read merges inside each partition only, as the scan views do (docs/spec/data.md#exact-counts).
const PER_PARTITION: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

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

/// A PostgreSQL session of its own, for the job lock `what`: the lock ends with the session, so a crash frees it, and
/// no other statement of the store waits behind it.
async fn lock_session(store: &Store, what: &'static str) -> Result<tokio_postgres::Client, Error> {
    let (client, connection) = store
        .pg_config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(crate::pg_error(format!("connect for the job lock {what}")))?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::warn!(error = %e, lock = what, "connection of a job lock ended");
        }
    });
    Ok(client)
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
