//! ClickHouse and PostgreSQL: migrations, the write chain, the dedupe map, the governor, the database commands. The only crate that writes the record.
//!
//! The sub-lanes have their own entry points, so they never edit this file: `migrations` and `pg::rows` (lane
//! store-schema), `ops` with `OpsCmd` (lane store-ops) (docs/spec/code.md#lanes).

pub mod alias;
pub mod applied;
pub mod calendar;
pub mod canon;
pub mod census;
pub mod census_reads;
pub mod chain;
pub mod client;
pub mod config_log;
pub mod coordination;
pub mod counted;
pub mod coverage;
pub mod dedupe;
pub mod discover;
pub mod disk;
pub mod disk_sync;
pub mod engines;
pub mod evidence;
pub mod governor;
pub mod interrupt;
mod kind_lists;
pub mod locator;
pub mod lookup;
pub mod metrics;
pub mod migrations;
pub mod ops;
pub mod periods;
pub mod pg;
mod problem;
pub mod rank;
mod reach;
pub mod reading;
pub mod registry;
pub mod sql;
#[cfg(feature = "testkit")]
pub mod testkit;
pub mod transfer;
mod url;
pub mod writer;

use std::fmt;
use std::future::Future;
use std::num::NonZeroU16;

use bigbrotr_core::doc::Document;
use client::{Client, Places};
use reach::{NoConnection, Tries, Unreachable};
use url::ClickHouseUrl;

pub use migrations::MigrateDoc;
pub use url::engine_names;

/// The two engines. The name is the folder of its migrations and the word of every message about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    ClickHouse,
    Postgres,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::ClickHouse => "clickhouse",
            Engine::Postgres => "postgres",
        }
    }

    /// The name for a person.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Engine::ClickHouse => "ClickHouse",
            Engine::Postgres => "PostgreSQL",
        }
    }
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The errors of the store. A message never holds an engine URL: it can hold a password.
#[derive(Debug)]
pub enum Error {
    /// An engine URL that cannot be read.
    Url {
        engine: Engine,
        reason: &'static str,
    },
    /// An engine took no connection when a command, a role or a check opened its first one.
    Unreachable(Box<Unreachable>),
    /// A ClickHouse request failed; `at` says which step.
    ClickHouse {
        at: String,
        source: clickhouse::error::Error,
    },
    /// A PostgreSQL request failed; `at` says which step.
    Postgres {
        at: String,
        source: tokio_postgres::Error,
    },
    /// The ledger holds a SHA-256 for `file` that differs from the file of this binary, or a version that this
    /// binary has no file for: another build made the database (docs/spec/data.md#earlier-database).
    Changed { engine: Engine, file: String },
    /// ClickHouse started without the users and rights of this build (`migrations::access`).
    OtherRights,
    /// The ledger holds a version above the last migration that this binary knows.
    Newer {
        engine: Engine,
        ledger: u32,
        known: u32,
    },
    /// Another process holds the collect lock of this database (docs/spec/collect.md#role), or held it after this writer
    /// opened and left a journal row with the number of an epoch of this writer.
    CollectLocked,
    /// The writer of collect took its lock again on a new session and found another token of the collect fence: a
    /// prune or the start of another collect replaced it while this writer had no session
    /// (docs/spec/collect.md#collect-fence). The writer writes nothing more; collect exits 1.
    CollectFenced,
    /// Another session of this database holds the census lock, exclusive or shared (docs/spec/data.md#postgresql): the
    /// census exits 1.
    CensusLocked,
    /// The import run `run` writes nothing more (docs/spec/data.md#import): another process writes it, an insert of its
    /// earlier process did not end, or an earlier request of it failed.
    Import {
        run: NonZeroU16,
        reason: &'static str,
    },
    /// A row of an epoch cites a relay id that the registry does not hold, so its `relays` copy cannot be written.
    NoRelay { relay: u32 },
    /// The disk did not take the rows of this process, or `syncfs` cannot be asked (docs/spec/flow.md#one-sync): what
    /// they belong to is not acknowledged. `reason` names the folder and the error of the kernel.
    DiskSync { reason: String },
    /// ClickHouse does not sync the inserts into `tables`, and no folder that this process sees is on their disk
    /// (docs/spec/flow.md#one-sync): it writes nothing.
    NotSynced { tables: Vec<String> },
    /// PostgreSQL did not answer a step in `after_s` seconds: the transaction of an epoch (5 s,
    /// docs/spec/flow.md#epoch) or a new connection (its connect timeout).
    Timeout { at: String, after_s: u64 },
    /// An epoch of collect is not over after `waited_s` seconds, so `doctor` cannot tell its bodies from a fault
    /// (docs/spec/data.md#write-chain). `epoch`: the oldest one in flight at the call; `None` when no number is open and
    /// an insert of a collect that is gone still runs.
    EpochInFlight { epoch: Option<i64>, waited_s: u64 },
    /// A ledger is behind this binary, so the tables of the command can be missing and it ran nothing: one detail per
    /// engine behind, the text of `doctor` (docs/spec/cli.md#short-commands).
    Behind { details: Vec<String> },
    /// `BIGBROTR_BACKUP_URL` names no backup target (docs/spec/cli.md#backup).
    NoBackupTarget,
    /// `backup run` refused before it wrote anything: credentials that cannot be read, or a `file://` target on the
    /// file system of the data (docs/spec/deploy.md#backup). `fix` is the way on.
    BackupRefused { reason: String, fix: String },
    /// `restore` refused before it wrote a row: no confirmation or a wrong one, engines that are not empty, a backup of
    /// other schema files, a file that it cannot write (docs/spec/cli.md#backup). `fix` is the way on.
    RestoreRefused { reason: String, fix: String },
    /// A backup did not end: the job lock `backup` stayed held, or the target failed. `detail` says what was written.
    BackupFailed { detail: String, fix: String },
    /// A restore did not end, for the same reasons: `detail` says what is left in the engines.
    RestoreFailed { detail: String, fix: String },
    /// The id or tag that `restore` or `backup verify` names has no complete backup at the target: exit 4
    /// (docs/spec/cli.md#exit-codes). `detail` names both, `fix` the list of the backups.
    BackupNotFound { detail: String, fix: String },
    /// `prune` refused before it changed anything: the file still collects the months, the confirmation is not the
    /// month, or the user may not drop (docs/spec/config.md#prune). `fix` is the way on, one step a line.
    PruneRefused { reason: String, fix: String },
    /// A prune action holds the advisory lock `prune` in another process (docs/spec/data.md#prune-restart).
    PruneRunning { detail: String },
    /// A prune by kind, author or id, or `--to`, has no room for its next partition (docs/spec/data.md#prune,
    /// "Rewrites under a full disk"): refused before step 0 with no row, or stopped between two partitions with its row
    /// `running`. `detail` says which and the state left; `fix` is the way on.
    PruneNoRoom { detail: String, fix: String },
    /// `prune --id` finds no event, and an incomplete `id_index` can hide it (docs/spec/cli.md#prune): before step 0 with
    /// no row, or at step 1 with its row `running`. Nothing is removed. `detail` says which; `fix` is the way on.
    PruneIndexIncomplete {
        detail: String,
        fix: String,
        /// How much of the table is there, in percent; `None`: the event is being stored.
        progress: Option<u8>,
    },
    /// A prune gave up its wait: for the writers of bodies to stop, before its first step (docs/spec/collect.md#prune-pause,
    /// step 3), or for a statement that writes stored rows again (docs/spec/data.md#no-row-comes-back). `detail` names the
    /// writer, collect or an import, and what still ran of it: its lock, or its inserts with that lock free; or the
    /// statement. `fix` is the way on.
    CollectNotStopped { detail: String, fix: String },
    /// A query with the id of `table` of the form `form` (`chain` of collect, `census` of the census) still runs
    /// (ClickHouse code 216): an insert of an earlier process that the engine did not stop in 60 s, an earlier insert of
    /// this writer after a lost connection, or a query of another user. It holds no engine text, which holds the id and
    /// so the token (docs/spec/data.md#writer-stopped).
    ChainHeld {
        table: &'static str,
        form: &'static str,
    },
    /// ClickHouse said that a delete of rows of `table` is done, and rows of it are still there: the table came from a
    /// restore, and the engine did not load it since.
    NotDeleted { table: &'static str },
    /// `migrate` waited `waited_s` for the schema lock, and these sessions still held it: it deleted its announcement
    /// and applied nothing (docs/spec/deploy.md#upgrade).
    SchemaHeld { waited_s: u64, holders: Vec<String> },
    /// `migrate` refused before it wrote anything: no backup before a migration, or a `--confirm` that names no heavy
    /// migration (docs/spec/cli.md#migrate). `fix` is the way on.
    MigrateRefused { reason: String, fix: String },
    /// An epoch holds a row of `table` (`transitions` or `retention`) and no `ok` final row of its session `session` on
    /// its relay: a bug of the code that pushed it. No row of the epoch is written and nothing is acknowledged
    /// (docs/spec/data.md#transitions).
    NoOkFinalRow { table: &'static str, session: u64 },
    /// An epoch of a writer with provenance `off` holds rows of `table` (one of the tables with a row per relay:
    /// `sightings`, `samples`, `transitions`, `retention`), or the chain of such a writer got one: a bug of the code
    /// that pushed them. No row of the epoch is written and nothing is acknowledged (docs/spec/collect.md#levels,
    /// #nip77).
    ProvenanceOffRow { table: &'static str, rows: u64 },
    /// ClickHouse took the rows of `table` for the stored bodies of a cut epoch or block, and `lacks` of them have none
    /// there: the epoch stays in its journal and the block keeps its number (docs/spec/data.md#unclean-stop).
    LocatorRows { table: &'static str, lacks: u64 },
    /// An event that this installation signed names a relay by a secret path: a bug of the code that made it. It is not
    /// stored and goes nowhere (docs/spec/nip66.md#own-events). No text of it is here, for the path is a credential.
    SecretNamed { kind: i32 },
    /// ClickHouse answered a statement of `bigbrotr sql` with an error, or with an answer of another form than asked:
    /// `detail` is the engine's text as it gave it (docs/spec/cli.md#sql), which can hold bytes of the record, so a
    /// terminal shows it inert. `fix` is the way on: for a timeout, the hint of docs/spec/api.md#sql-limits.
    SqlFailed { detail: String, fix: String },
    /// The rows of `bigbrotr sql` could not be written to the file of `--out` for a cause that can pass later (a full
    /// disk, an I/O error): `reason` names the file and the cause. The file is written whole or not at all, so nothing
    /// was written there. `fix` is the way on.
    SqlOutFailed { reason: String, fix: String },
    /// Ctrl-C stopped the command (docs/spec/cli.md#exit-codes, exit 130): `done` says what it had already written,
    /// `fix` is the way on.
    Interrupted { done: String, fix: String },
    /// `bigbrotr sql` cannot run as asked: the secret file `ch_reader` breaks a file rule, ClickHouse refused the login
    /// of `reader`, the statement chooses the form of its own answer or has no result set for `--out`, or no ClickHouse
    /// client is on `PATH`. `fix` is the way on.
    SqlRefused { reason: String, fix: String },
}

impl Error {
    /// ClickHouse refused a query because its user runs as many as it may at once: the same query can pass later.
    pub fn is_busy(&self) -> bool {
        matches!(self, Error::ClickHouse { source, .. } if client::is_refused(source))
    }

    /// ClickHouse answered the statement with an error, so one of other rows can pass. Not so when it had no place for
    /// it, or cancelled it for a `migrate`.
    pub fn is_of_statement(&self) -> bool {
        matches!(
            self,
            Error::ClickHouse { source: source @ clickhouse::error::Error::BadResponse(_), .. }
                if !client::is_refused(source) && !ops::bulk::cancelled(source)
        )
    }

    /// The engine refused the statement its memory: `MEMORY_LIMIT_EXCEEDED`, or `CANNOT_WRITE_AFTER_BUFFER_CANCELED`,
    /// with which the same refusal answers when another thread of the statement was writing at that moment
    /// (docs/spec/statistics.md#slice-cut). The text of the engine can quote the bytes of an id, and of a text that is
    /// not UTF-8 the client keeps the code alone, with no full stop after it.
    pub fn is_over_memory(&self) -> bool {
        matches!(
            self,
            Error::ClickHouse {
                source: clickhouse::error::Error::BadResponse(text),
                ..
            } if matches!(text.split('.').next(), Some("Code: 241" | "Code: 734"))
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Url { engine, reason } => write!(f, "the {engine} URL cannot be read: {reason}"),
            Error::Unreachable(u) => write!(f, "{}: {}", u.address, u.cause),
            Error::ClickHouse { at, source } => write!(f, "clickhouse: {at}: {source}"),
            Error::Postgres { at, source } => match source.as_db_error() {
                Some(db) => write!(f, "postgres: {at}: {}", db.message()),
                None => write!(f, "postgres: {at}: {source}"),
            },
            Error::Changed { engine, file } => write!(
                f,
                "migrations/{engine}/{file}: another build made this database, and no build before the release 1.0.0 keeps \
                 data: stop the installation, delete the folder BIGBROTR_DATA (./data by default) and start again"
            ),
            Error::Newer {
                engine,
                ledger,
                known,
            } => write!(
                f,
                "schema is newer than this binary: {engine} {ledger:04}; this binary knows up to {engine} {known:04}; \
                 use bigbrotr {} or newer, or restore the backup tagged before the upgrade",
                next_release()
            ),
            Error::OtherRights => f.write_str(
                "clickhouse started without the users and rights of this build: \
                 deploy/clickhouse/config.d/access.xml was missing or of another one",
            ),
            Error::CollectLocked => f.write_str("another collect holds this database"),
            Error::CollectFenced => f.write_str(
                "a prune or another collect changed this database while this collect had lost its lock session",
            ),
            Error::CensusLocked => f.write_str("another census holds this database"),
            Error::Import { run, reason } => write!(f, "import {run}: {reason}"),
            Error::NoRelay { relay } => write!(f, "relay {relay} is not in the registry"),
            Error::DiskSync { reason } => {
                write!(f, "the disk did not take the rows: {reason}; nothing of them is acknowledged")
            }
            Error::NotSynced { tables } => write!(
                f,
                "ClickHouse does not sync the inserts into {}, and this process sees no folder of their disk; nothing \
                 that it writes is acknowledged",
                tables.join(", ")
            ),
            Error::Timeout { at, after_s } => write!(f, "postgres: {at}: no answer in {after_s} s"),
            Error::EpochInFlight { epoch, waited_s } => {
                match epoch {
                    Some(epoch) => write!(f, "epoch {epoch} of collect")?,
                    None => f.write_str("an insert of a collect that is gone")?,
                }
                write!(
                    f,
                    " is still in flight after {waited_s} s: its events can be written and its sightings not yet, so \
                     the events without sighting cannot be counted now"
                )
            }
            Error::Behind { details } => write!(f, "{}; nothing was changed", details.join("; ")),
            Error::NoBackupTarget => f.write_str(
                "no backup target is set: BIGBROTR_BACKUP_URL in .env is empty",
            ),
            Error::BackupRefused { reason, .. } | Error::RestoreRefused { reason, .. } => {
                write!(f, "{reason}; nothing was written")
            }
            Error::BackupFailed { detail, .. } | Error::RestoreFailed { detail, .. } => {
                f.write_str(detail)
            }
            Error::BackupNotFound { detail, .. } => write!(f, "{detail}; nothing was changed"),
            Error::PruneRefused { reason, .. } => write!(f, "{reason}; nothing was changed"),
            Error::PruneRunning { detail } => write!(f, "{detail}; this prune changed nothing"),
            Error::PruneNoRoom { detail, .. } | Error::PruneIndexIncomplete { detail, .. } => {
                f.write_str(detail)
            }
            Error::CollectNotStopped { detail, .. } => {
                write!(f, "{detail}; the prune removed nothing more")
            }
            Error::ChainHeld { table, form } => write!(
                f,
                "clickhouse: a query with the {form} id of {table} still runs and was not stopped"
            ),
            Error::NotDeleted { table } => write!(
                f,
                "ClickHouse says that the rows of {table} are deleted, and they are still there; the prune is not done"
            ),
            Error::SchemaHeld { waited_s, holders } => write!(
                f,
                "the schema lock is still held after {waited_s} s by: {}; the announcement is deleted, nothing was \
                 applied, and the old roles go on",
                holders.join("; ")
            ),
            Error::MigrateRefused { reason, .. } => write!(f, "{reason}; nothing was changed"),
            Error::NoOkFinalRow { table, session } => write!(
                f,
                "an epoch holds a {table} row of session {session} without its ok final row: a bug; nothing of it was \
                 written"
            ),
            Error::ProvenanceOffRow { table, rows } => write!(
                f,
                "an epoch holds {rows} {table} rows with provenance off: a bug; nothing of it was written"
            ),
            Error::LocatorRows { table, lacks } => write!(
                f,
                "{lacks} stored bodies of a cut epoch or block have no row in {table} after its insert; it stays open"
            ),
            Error::SecretNamed { kind } => write!(
                f,
                "an own event of kind {kind} names a relay by a secret path: a bug; it was not stored"
            ),
            Error::SqlFailed { detail, .. } => f.write_str(detail),
            Error::SqlOutFailed { reason, .. } => write!(f, "{reason}; nothing was written to it"),
            Error::SqlRefused { reason, .. } => f.write_str(reason),
            Error::Interrupted { done, .. } => f.write_str(done),
        }
    }
}

/// The first release after this binary, `MAJOR.(MINOR + 1).0`: a newer schema comes from a later release, and before
/// v1.0 no patch release changes the schema (docs/spec/deploy.md#upgrade).
fn next_release() -> String {
    let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap_or(0);
    format!(
        "{}.{}.0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        minor.saturating_add(1)
    )
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::ClickHouse { source, .. } => Some(source),
            Error::Postgres { source, .. } => Some(source),
            Error::Url { .. }
            | Error::Unreachable(_)
            | Error::Changed { .. }
            | Error::OtherRights
            | Error::Newer { .. }
            | Error::CollectLocked
            | Error::CollectFenced
            | Error::CensusLocked
            | Error::Import { .. }
            | Error::NoRelay { .. }
            | Error::DiskSync { .. }
            | Error::NotSynced { .. }
            | Error::Timeout { .. }
            | Error::EpochInFlight { .. }
            | Error::Behind { .. }
            | Error::NoBackupTarget
            | Error::BackupRefused { .. }
            | Error::RestoreRefused { .. }
            | Error::BackupFailed { .. }
            | Error::RestoreFailed { .. }
            | Error::BackupNotFound { .. }
            | Error::PruneRefused { .. }
            | Error::PruneRunning { .. }
            | Error::PruneNoRoom { .. }
            | Error::PruneIndexIncomplete { .. }
            | Error::CollectNotStopped { .. }
            | Error::ChainHeld { .. }
            | Error::NotDeleted { .. }
            | Error::SchemaHeld { .. }
            | Error::MigrateRefused { .. }
            | Error::NoOkFinalRow { .. }
            | Error::ProvenanceOffRow { .. }
            | Error::LocatorRows { .. }
            | Error::SecretNamed { .. }
            | Error::SqlFailed { .. }
            | Error::SqlOutFailed { .. }
            | Error::SqlRefused { .. }
            | Error::Interrupted { .. } => None,
        }
    }
}

/// A number of items as a row or a document gives it.
pub(crate) fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

pub(crate) fn ch_error(at: impl Into<String>) -> impl FnOnce(clickhouse::error::Error) -> Error {
    let at = at.into();
    move |source| Error::ClickHouse { at, source }
}

pub(crate) fn pg_error(at: impl Into<String>) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let at = at.into();
    move |source| Error::Postgres { at, source }
}

/// One installation: the ClickHouse database of the record and the PostgreSQL database of coordination.
pub struct Store {
    ch: Client,
    /// One connection that the requests of the store share, opened again after it ended: each read and write of the
    /// store runs on it through `pg::Shared::run`. `migrate` holds its advisory lock and its transactions on it.
    pg: pg::Shared,
    /// The PostgreSQL URL: the writer opens its own connection with it, for its transactions.
    pg_config: tokio_postgres::Config,
    /// The connection of the transactions of the store itself (`Store::relay_host`): a transaction on `pg` would
    /// take in every request that another task sends on it meanwhile. Opened at its first use.
    pg_tx: pg::Slot,
    /// The ClickHouse URL without its password: `bigbrotr sql` names its address and opens the client on its host.
    ch_url: ClickHouseUrl,
    /// The database of the record: that of the URL, else the one of the user, which the first lookup asks for.
    database: tokio::sync::OnceCell<String>,
    /// How the rows that this store and its writers send get onto the disk (`Store::with_disk`).
    disk: disk_sync::DiskSync,
    /// The stopped imports whose blocks `free_stopped_writers` wrote again and that wait for a call.
    leaving: writer::Leaving,
    /// What the last prune that stopped for room wrote in this process (`ops::prune::Copied`).
    copied: std::sync::Mutex<Option<ops::prune::Covered>>,
}

/// An error when ClickHouse does not take the login of `client`, or does not answer. A refusal for want of a place is
/// an answer: the engine is up, and the statement that follows waits for its place.
async fn answers(client: &clickhouse::Client) -> Result<(), Error> {
    match client.query("SELECT 1").execute().await {
        Err(e) if !client::is_refused(&e) => Err(ch_error("connect")(e)),
        _ => Ok(()),
    }
}

/// The error `e` of ClickHouse with what PostgreSQL does now: `status` works without ClickHouse, so a person can go on.
async fn beside(mut e: Error, pg: &tokio_postgres::Config) -> Error {
    if let Error::Unreachable(u) = &mut e {
        let answer = postgres_client(pg).await;
        u.postgres = Some(answer.map(|_| ()).map_err(|e| NoConnection {
            address: reach::postgres_address(pg),
            cause: reach::why(&e),
        }));
    }
    e
}

impl Store {
    /// `clickhouse_url`: `http://user:password@host:port/database`; `postgres_url`: a libpq URL. Both connect as the
    /// admin user of the engine. An engine that takes no connection is tried 3 times in 6 s: this is the connect of a
    /// command, for which a person waits.
    pub async fn connect(clickhouse_url: &str, postgres_url: &str) -> Result<Store, Error> {
        let (ch, pg) = parse_urls(clickhouse_url, postgres_url)?;
        Store::reach(&ch, &pg, Tries::patient).await
    }

    /// `connect` with one try: for a check of how the engines are now, and for a caller that tries again itself.
    pub async fn connect_once(clickhouse_url: &str, postgres_url: &str) -> Result<Store, Error> {
        let (ch, pg) = parse_urls(clickhouse_url, postgres_url)?;
        Store::reach(&ch, &pg, Tries::one).await
    }

    /// `connect` within 3 s, for a command whose answer says that an engine is down.
    pub async fn connect_now(clickhouse_url: &str, postgres_url: &str) -> Result<Store, Error> {
        let (ch, pg) = parse_urls(clickhouse_url, postgres_url)?;
        let ends = tokio::time::Instant::now() + reach::NOW;
        let client = tokio::time::timeout_at(ends, reached(&ch, &pg, Tries::quick)).await;
        let client =
            client.unwrap_or_else(|_| Err(reach::silent(Engine::ClickHouse, ch.origin.clone())))?;
        let shared = tokio::time::timeout_at(ends, pg::Shared::open(&pg, Tries::quick())).await;
        let silent = |_| {
            Err(reach::silent(
                Engine::Postgres,
                reach::postgres_address(&pg),
            ))
        };
        Ok(Store::of(client, shared.unwrap_or_else(silent)?, &ch, &pg))
    }

    /// `connect`, as the ClickHouse user `user` with `password` in place of the one of the URL: a role with a second
    /// user takes its password from a secret file (docs/spec/deploy.md#secrets).
    pub async fn connect_as(
        clickhouse_url: &str,
        postgres_url: &str,
        user: &str,
        password: &str,
    ) -> Result<Store, Error> {
        let (ch, pg) = parse_urls(clickhouse_url, postgres_url)?;
        let ch = ClickHouseUrl {
            user: user.to_owned(),
            password: password.to_owned(),
            ..ch
        };
        Store::reach(&ch, &pg, Tries::patient).await
    }

    async fn reach(
        ch: &ClickHouseUrl,
        pg: &tokio_postgres::Config,
        tries: fn() -> Tries,
    ) -> Result<Store, Error> {
        let client = reached(ch, pg, tries).await?;
        let shared = pg::Shared::open(pg, tries()).await?;
        Ok(Store::of(client, shared, ch, pg))
    }

    #[cfg(feature = "testkit")]
    pub(crate) async fn open(
        ch: &ClickHouseUrl,
        pg: &tokio_postgres::Config,
    ) -> Result<Store, Error> {
        let client = clickhouse_client(ch);
        answers(&client).await?;
        Store::unasked(client, ch, pg).await
    }

    /// The store whose reads end in ClickHouse when their caller stops waiting for them.
    pub fn ending_dropped_reads(mut self) -> Store {
        self.ch = self
            .ch
            .with_setting("cancel_http_readonly_queries_on_client_close", "1");
        self
    }

    /// This store with the places `places` in ClickHouse, new ones: no statement of it waits for one of another store.
    pub fn with_places(mut self, places: Places) -> Store {
        self.ch = self.ch.with_places(places);
        self
    }

    /// This store with its refusals counted by `metrics`, which the role serves and says (`Refusals`).
    pub fn with_metrics(mut self, metrics: &metrics::StoreMetrics) -> Store {
        self.ch = self.ch.with_refusals(metrics.refusals.clone());
        self
    }

    /// Since when the oldest statement of the part of this store waits for ClickHouse to take it, Unix ms.
    pub fn refused_since_ms(&self) -> Option<i64> {
        self.ch.refused_since_ms()
    }

    /// One statement that reads nothing: an error when ClickHouse does not answer now.
    pub async fn clickhouse_answers(&self) -> Result<(), Error> {
        answers(self.ch.unplaced()).await
    }

    /// The most statements of its login that ClickHouse takes at one time; `None` for a login with no such limit.
    pub async fn login_most(&self) -> Result<Option<usize>, Error> {
        let most: u64 = self
            .ch
            .query("SELECT toUInt64(getSetting('max_concurrent_queries_for_user'))")
            .fetch_one()
            .await
            .map_err(ch_error("read the limits of the login"))?;
        Ok(usize::try_from(most).ok().filter(|n| *n > 0))
    }

    /// The most statements that ClickHouse takes at one time, and those that run now but this one, by user, the most
    /// first. ClickHouse answers it also when every place is taken: a `SELECT` of `system.processes` alone waits for none.
    pub async fn clickhouse_statements(&self) -> Result<(u64, Vec<(String, u64)>), Error> {
        let rows: Vec<(String, u64, u64)> = self
            .ch
            .unplaced()
            .query(
                "SELECT user, countIf(query_id != queryID()) AS n, \
                   assumeNotNull((SELECT toUInt64(value) FROM system.server_settings \
                     WHERE name = 'max_concurrent_queries')) \
                 FROM system.processes GROUP BY user ORDER BY n DESC, user",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the statements that run"))?;
        let most = rows.first().map_or(0, |(_, _, most)| *most);
        let users = rows.into_iter().filter(|(_, n, _)| *n > 0);
        Ok((most, users.map(|(user, n, _)| (user, n)).collect()))
    }

    /// When the ClickHouse server started, Unix ms, to the second: it counts its time in whole seconds, so two readings
    /// of one start can differ by one.
    pub async fn clickhouse_started_ms(&self) -> Result<i64, Error> {
        self.ch
            .query("SELECT (toInt64(toUnixTimestamp(now())) - toInt64(uptime())) * 1000")
            .fetch_one()
            .await
            .map_err(ch_error("read the start of ClickHouse"))
    }

    /// The store on `client`, the client of the URL `ch`, whose ClickHouse this asks nothing.
    #[cfg(feature = "testkit")]
    async fn unasked(
        client: clickhouse::Client,
        ch: &ClickHouseUrl,
        pg: &tokio_postgres::Config,
    ) -> Result<Store, Error> {
        let shared = pg::Shared::open(pg, Tries::one()).await?;
        Ok(Store::of(client, shared, ch, pg))
    }

    fn of(
        client: clickhouse::Client,
        shared: pg::Shared,
        ch: &ClickHouseUrl,
        pg: &tokio_postgres::Config,
    ) -> Store {
        Store {
            ch: Client::new(client, Places::COMMANDS),
            pg: shared,
            pg_config: pg.clone(),
            pg_tx: pg::Slot::new(pg::Connection::new(pg.clone(), None)),
            ch_url: ClickHouseUrl {
                password: String::new(),
                ..ch.clone()
            },
            database: tokio::sync::OnceCell::new_with(ch.database.clone()),
            disk: disk_sync::DiskSync::default(),
            leaving: writer::Leaving::default(),
            copied: std::sync::Mutex::default(),
        }
    }

    /// The writer of the record, with the ClickHouse user of this store and a PostgreSQL connection of its own.
    pub async fn writer(&self) -> Result<writer::Writer, Error> {
        let pg = pg::Connection::new(self.pg_config.clone(), None);
        writer::Writer::open(self.ch.clone(), pg, self.disk.clone()).await
    }

    /// The writers of the two lanes of collect: the connection of each holds the collect lock of `lock` and takes it
    /// again when it is a new one (`Store::collect_lock`, docs/spec/collect.md#role).
    pub async fn collect_writers(
        &self,
        lock: pg::CollectLock,
    ) -> Result<writer::Lanes<writer::Writer>, Error> {
        let bulk = lock.beside();
        let connections = writer::Lanes { live: lock.0, bulk };
        let clients = writer::Lanes {
            live: self.ch.with_places(Places::LIVE),
            bulk: self.ch.with_places(Places::HISTORY),
        };
        writer::Writer::lanes(clients, connections, self.disk.clone()).await
    }

    /// The queries with a chain id of this installation that run now: the writer of collect has stopped only when this
    /// is 0 and nobody holds the collect lock (docs/spec/data.md#writer-stopped). It needs the column `query_id` of
    /// `system.processes`; a user without it gets the engine's `ACCESS_DENIED`, never 0.
    pub async fn chain_inserts_running(&self) -> Result<u64, Error> {
        self.pg
            .run(pg::Again::Always, |c| {
                writer::ChainIds::read(&self.ch, c, writer::Form::Collect(writer::Lane::Live))
            })
            .await?
            .running(&self.ch)
            .await
    }

    /// The client of this store, its user in its database: for the paths of the query core, which hold their own SQL.
    /// The crates that may use it are those that may depend on an engine client (docs/spec/code.md#interfaces).
    pub fn clickhouse(&self) -> &Client {
        &self.ch
    }

    /// The client of this store for a read of the read path, which a request can count.
    pub fn reading(&self) -> reading::Reading {
        self.ch.clone().into()
    }

    /// The database of the record.
    async fn database(&self) -> Result<&str, Error> {
        let asked = || async {
            let name = self.reading().query("SELECT currentDatabase()").fetch_one();
            name.await.map_err(ch_error("read the database name"))
        };
        self.database
            .get_or_try_init(asked)
            .await
            .map(String::as_str)
    }

    pub(crate) fn clickhouse_url(&self) -> &ClickHouseUrl {
        &self.ch_url
    }

    /// `host:port` of the ClickHouse URL, as written in it.
    pub(crate) fn clickhouse_address(&self) -> &str {
        self.ch_url
            .origin
            .strip_prefix("http://")
            .unwrap_or(&self.ch_url.origin)
    }

    /// The newest connection of the store, open or not: it never opens one. The doors of the sub-lanes (`migrate`,
    /// `ops`) take it; a call through `postgres_run` opens a new one.
    pub(crate) fn postgres(&self) -> &tokio_postgres::Client {
        self.pg.client()
    }

    /// Runs `call` on the connection of the store, opened again when it ended (`pg::Shared::run`).
    pub(crate) async fn postgres_run<'s, T, F, Fut>(
        &'s self,
        again: pg::Again,
        call: F,
    ) -> Result<T, Error>
    where
        F: Fn(&'s tokio_postgres::Client) -> Fut,
        Fut: Future<Output = Result<T, Error>>,
    {
        self.pg.run(again, call).await
    }
}

/// The two engine URLs as `Store::connect` reads them, before any I/O.
fn parse_urls(
    clickhouse_url: &str,
    postgres_url: &str,
) -> Result<(ClickHouseUrl, tokio_postgres::Config), Error> {
    let ch = ClickHouseUrl::parse(clickhouse_url).map_err(|reason| Error::Url {
        engine: Engine::ClickHouse,
        reason,
    })?;
    Ok((ch, postgres_config(postgres_url)?))
}

/// A libpq URL, before any I/O.
pub(crate) fn postgres_config(url: &str) -> Result<tokio_postgres::Config, Error> {
    url.parse::<tokio_postgres::Config>()
        .map_err(|_| Error::Url {
            engine: Engine::Postgres,
            reason: "not a PostgreSQL URL",
        })
}

fn connect_wait(config: &tokio_postgres::Config) -> std::time::Duration {
    config
        .get_connect_timeout()
        .copied()
        .unwrap_or(reach::ANSWER)
}

/// The error of a new connection that PostgreSQL did not answer in the connect timeout of `config`.
pub(crate) fn connect_timed_out(config: &tokio_postgres::Config) -> Error {
    Error::Timeout {
        at: "connect".to_owned(),
        after_s: connect_wait(config).as_secs(),
    }
}

/// The client of one PostgreSQL connection, whose connection task runs until the client drops or the server ends it,
/// and how that task ended (`pg::Ended`). The connect timeout of the URL, else `reach::ANSWER`, bounds the whole
/// connect: `tokio-postgres` bounds only the TCP connect with it, and a server that takes the socket and never answers
/// would hang the call.
pub(crate) async fn postgres_client(
    config: &tokio_postgres::Config,
) -> Result<(tokio_postgres::Client, pg::Ended), Error> {
    let wait = connect_wait(config);
    let (client, connection) = tokio::time::timeout(wait, config.connect(tokio_postgres::NoTls))
        .await
        .map_err(|_| connect_timed_out(config))?
        .map_err(pg_error("connect"))?;
    let (end, ended) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let done = connection.await;
        if let Err(e) = &done {
            tracing::warn!(error = %e, "postgres connection ended");
        }
        // The task fails with an answer that ends the session only when no request waited for it: the answer of a
        // request goes to that request.
        end.send_replace(Some(done.is_err_and(|e| pg::server_end(&e))));
    });
    Ok((client, pg::Ended::new(ended)))
}

/// The hosts of the two engine URLs, for the dial guard, which refuses an engine address on every port
/// (docs/spec/collect.md#dial-guard): the ClickHouse host, then each TCP host and each `hostaddr` of the PostgreSQL
/// URL, in order, each once, an IPv6 literal without brackets. A Unix socket folder is no host. The ClickHouse host is
/// the one that the client dials: a host that its URL parser could read in another way is refused (`url::checked_host`).
/// No connection and no lookup: the caller resolves a name. Why here: the store is the one reader of these URLs, and only
/// `tokio-postgres` knows every form of a libpq URL (docs/spec/code.md#dependency-rules).
pub fn engine_hosts(clickhouse_url: &str, postgres_url: &str) -> Result<Vec<String>, Error> {
    let (ch, pg) = parse_urls(clickhouse_url, postgres_url)?;
    let tcp = pg.get_hosts().iter().filter_map(|h| match h {
        tokio_postgres::config::Host::Tcp(name) => Some(name.clone()),
        tokio_postgres::config::Host::Unix(_) => None,
    });
    let addrs = pg.get_hostaddrs().iter().map(ToString::to_string);
    let mut hosts: Vec<String> = Vec::new();
    for host in std::iter::once(ch.host).chain(tcp).chain(addrs) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// The client of `ch` once ClickHouse has answered it. An error says too whether PostgreSQL, at `pg`, is down with it.
async fn reached(
    ch: &ClickHouseUrl,
    pg: &tokio_postgres::Config,
    tries: fn() -> Tries,
) -> Result<clickhouse::Client, Error> {
    let client = clickhouse_client(ch);
    let mut asked = tries();
    // The client connects at the first request: this one fails at once on a wrong address, user or database.
    loop {
        let answer = tokio::time::timeout(reach::ANSWER, answers(&client)).await;
        let silent = |_| ch_error("connect")(clickhouse::error::Error::TimedOut);
        let Err(e) = answer.map_err(silent).flatten() else {
            return Ok(client);
        };
        match asked.next(Engine::ClickHouse, || ch.origin.clone(), e) {
            Ok(wait) => tokio::time::sleep(wait).await,
            Err(e) => return Err(beside(e, pg).await),
        }
    }
}

/// Whether the ClickHouse of `url` answers its user within `NOW`.
pub async fn clickhouse_answers(url: &str) -> bool {
    match clickhouse_at(url) {
        Some(ch) => {
            let answer = tokio::time::timeout(reach::NOW, answers(ch.unplaced())).await;
            matches!(answer, Ok(Ok(())))
        }
        None => false,
    }
}

/// The client of the user of `url`, which connects at its first request; `None` for a URL that is none.
pub fn clickhouse_at(url: &str) -> Option<Client> {
    let ch = clickhouse_client(&ClickHouseUrl::parse(url).ok()?);
    Some(Client::new(ch, Places::COMMANDS))
}

pub(crate) fn clickhouse_client(url: &ClickHouseUrl) -> clickhouse::Client {
    let client = clickhouse::Client::default()
        .with_url(&url.origin)
        .with_user(&url.user)
        .with_password(&url.password);
    match &url.database {
        Some(db) => client.with_database(db),
        None => client,
    }
}

/// The database commands of the binary, flattened into its command tree (docs/spec/code.md#workspace).
#[derive(clap::Subcommand, Debug)]
pub enum StoreCmd {
    /// Apply pending schema migrations; --dry-run prints the plan
    Migrate(migrations::MigrateCmd),
    #[command(flatten)]
    Ops(ops::OpsCmd),
    /// Run SQL, or open the ClickHouse client, as the reader user
    Sql(sql::SqlCmd),
}

/// The document of a database command that ran to its end; the binary prints it as JSON or renders its text.
#[derive(Debug)]
pub enum Report {
    Migrate(MigrateDoc),
    Ops(ops::OpsReport),
    Sql(sql::SqlAnswer),
}

impl StoreCmd {
    pub async fn run(self, store: &Store) -> Result<Report, Error> {
        match self {
            StoreCmd::Migrate(cmd) => cmd.run(store).await.map(Report::Migrate),
            StoreCmd::Ops(cmd) => cmd.run(store).await.map(Report::Ops),
            StoreCmd::Sql(cmd) => cmd.run(store).await.map(Report::Sql),
        }
    }

    /// The document types of the database commands, for `bigbrotr schema json` (docs/spec/cli.md#json-contract), but
    /// `migrate`: the binary completes that document with its part on the configuration file.
    pub fn documents() -> Vec<Document> {
        ops::OpsCmd::DOCUMENTS
            .iter()
            .copied()
            .chain([sql::DOCUMENT, lookup::CANDIDATES])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    // Property: a refusal of memory is known by its two codes, with the text of the engine and without it, and no other
    // code is one. Source of truth: the forms that the client gave for one statement on ClickHouse 26.8.73.10, and the
    // two texts of code 734 that a fill at a memory limit gave there.
    #[test]
    fn over_memory_by_its_code() {
        let refused = |text: &str| {
            super::Error::ClickHouse {
                at: "a test".to_owned(),
                source: clickhouse::error::Error::BadResponse(text.to_owned()),
            }
            .is_over_memory()
        };
        assert!(refused(
            "Code: 241. DB::Exception: Query memory limit exceeded: would use 38.15 MiB"
        ));
        assert!(refused("Code: 241"));
        for place in ["JoiningTransform", "FillingRightJoinSide"] {
            assert!(refused(&format!(
                "Code: 734. DB::Exception: Cannot write to canceled buffer: While executing {place}. \
                 (CANNOT_WRITE_AFTER_BUFFER_CANCELED)"
            )));
        }
        for other in [
            "Code: 24",
            "Code: 2410",
            "Code: 73",
            "Code: 243. DB::Exception: Cannot reserve 1.00 MiB, not enough space",
            "Code: 60. DB::Exception: Code: 241.",
            "Code: 60. DB::Exception: Code: 734.",
            "",
        ] {
            assert!(!refused(other), "{other}");
        }
    }

    // Property: a schema newer than the binary names both versions and the fix of docs/spec/deploy.md#upgrade: a
    // release after this one, or the backup tagged before the upgrade. Source of truth: the table of
    // docs/spec/deploy.md#upgrade ("use bigbrotr 0.N.0 or newer, or restore the backup tagged before the upgrade"), and
    // the version of this crate, read here from its text.
    #[test]
    fn newer_schema_names_its_fix() {
        let version: Vec<u32> = env!("CARGO_PKG_VERSION")
            .split('.')
            .map(|n| n.parse().unwrap())
            .collect();
        let e = super::Error::Newer {
            engine: super::Engine::Postgres,
            ledger: 42,
            known: 41,
        };
        assert_eq!(
            e.to_string(),
            format!(
                "schema is newer than this binary: postgres 0042; this binary knows up to postgres 0041; use bigbrotr \
                 {}.{}.0 or newer, or restore the backup tagged before the upgrade",
                version[0],
                version[1] + 1
            )
        );
        assert_eq!(e.exit_code(), 2);
    }

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: super::StoreCmd,
    }

    #[derive(Parser)]
    struct OpsCli {
        #[command(subcommand)]
        cmd: super::ops::OpsCmd,
    }

    fn names<C: CommandFactory>() -> Vec<String> {
        C::command()
            .get_subcommands()
            .map(|c| c.get_name().to_owned())
            .collect()
    }

    // Property: each host of the two URLs, once, in order; no socket folder. Source of truth: the URL forms of the
    // libpq manual (34.1.1, 34.1.2) and RFC 3986 3.2.2, read by hand.
    #[test]
    fn engine_hosts_case_table() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "http://bigbrotr:pw@127.0.0.1:18123/t_1_2",
                "postgresql://bigbrotr:pw@127.0.0.1:15432/t_1_2",
                &["127.0.0.1"],
            ),
            (
                "http://default:pw@clickhouse:8123/bigbrotr",
                "postgresql://bigbrotr:pw@postgres:5432/bigbrotr",
                &["clickhouse", "postgres"],
            ),
            (
                "http://[::1]:8123",
                "postgresql://u@[::1]:5432/db",
                &["::1"],
            ),
            (
                "http://clickhouse:8123",
                "postgresql://u@pg-a:5432,[2001:db8::7]:5433/db",
                &["clickhouse", "pg-a", "2001:db8::7"],
            ),
            (
                "http://clickhouse:8123",
                "postgresql://u@db.example/db?hostaddr=10.0.0.7",
                &["clickhouse", "db.example", "10.0.0.7"],
            ),
            (
                "http://clickhouse:8123",
                "host=postgres,pg-b hostaddr=10.0.0.7,fd00::2 dbname=db",
                &["clickhouse", "postgres", "pg-b", "10.0.0.7", "fd00::2"],
            ),
            (
                "http://clickhouse:8123",
                "postgresql://u@%2Fvar%2Frun%2Fpostgresql/db",
                &["clickhouse"],
            ),
            (
                "http://clickhouse",
                "postgresql:///db?host=/run/postgresql",
                &["clickhouse"],
            ),
        ];
        for (ch, pg, want) in cases {
            match super::engine_hosts(ch, pg) {
                Ok(got) => assert_eq!(got, *want, "{pg}"),
                Err(e) => panic!("{pg}: {e}"),
            }
        }
    }

    // Property: engine_hosts refuses each text that Store::connect refuses, with the same engine and reason, and the
    // message holds no part of the URL. Source of truth: Store::connect itself, which fails before any I/O here.
    #[tokio::test]
    async fn engine_hosts_refuses_what_connect_refuses() {
        let good_ch = "http://u:s3cret@clickhouse:8123/db";
        let good_pg = "postgresql://u:s3cret@postgres:5432/db";
        let cases = [
            (super::Engine::ClickHouse, "http://u:s3cret@/db", good_pg),
            (
                super::Engine::ClickHouse,
                "http://u:s3cret@:8123/db",
                good_pg,
            ),
            (super::Engine::ClickHouse, "https://u:s3cret@h:1", good_pg),
            (super::Engine::Postgres, good_ch, "s3cret"),
            (
                super::Engine::Postgres,
                good_ch,
                "postgresql://u:s3cret@[::1/db",
            ),
            (
                super::Engine::Postgres,
                good_ch,
                "postgresql://u:s3cret@h:port/db",
            ),
            (
                super::Engine::Postgres,
                good_ch,
                "host=h hostaddr=10.0.0.7,clickhouse password=s3cret",
            ),
        ];
        for (engine, ch, pg) in cases {
            let Err(super::Error::Url {
                engine: e1,
                reason: r1,
            }) = super::engine_hosts(ch, pg)
            else {
                panic!("engine_hosts: case {engine}: want Error::Url");
            };
            let Err(super::Error::Url {
                engine: e2,
                reason: r2,
            }) = super::Store::connect(ch, pg).await
            else {
                panic!("connect: case {engine}: want Error::Url");
            };
            assert_eq!((e1, r1), (engine, r2), "case {engine}");
            assert_eq!(e2, engine);
            let text = super::Error::Url { engine, reason: r1 }.to_string();
            assert!(!text.contains("s3cret"), "case {engine}");
        }
    }

    /// The host that a `clickhouse` client dials, or `None` when the client cannot read its URL and makes no request.
    /// Source of truth: the client itself. Its `Debug` prints the origin of its URL as `url::Url::parse` reads it
    /// (clickhouse 0.15.3, lib.rs), the parse that each request makes (query.rs); no parser of this crate is used.
    fn client_host(client: &clickhouse::Client) -> Option<String> {
        let debug = format!("{client:?}");
        let origin = debug
            .split_once("url: \"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .expect("the Debug of clickhouse::Client prints its url")
            .0;
        if origin == "<invalid url>" {
            return None;
        }
        let authority = origin.strip_prefix("http://").expect("an http origin");
        let host = match authority.strip_prefix('[') {
            Some(literal) => literal.split_once(']').expect("an IPv6 literal").0,
            None => authority
                .split_once(':')
                .map_or(authority, |(host, _)| host),
        };
        Some(host.to_owned())
    }

    /// One host: the same address when both are IP literals (`::ffff:7f00:1` is `::ffff:127.0.0.1`), else the same name.
    fn same_host(a: &str, b: &str) -> bool {
        match (a.parse::<std::net::IpAddr>(), b.parse::<std::net::IpAddr>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        }
    }

    // Property: the ClickHouse entry of engine_hosts is the host that the client of Store::connect dials, or both
    // engine_hosts and Store::connect refuse the URL with the same Error::Url. A refused row also says what the client
    // would dial for the raw text (`None`: no request), which is why the text is refused. Source of truth: the client
    // (`client_host`). The messages name the host part only, never the user info.
    #[tokio::test]
    async fn engine_hosts_names_the_host_the_client_dials() {
        let pg = "postgresql://u@postgres:5432/db";
        // (host and port, Ok(host of engine_hosts) or Err(what the client reads from the raw text))
        let cases: &[(&str, Result<&str, Option<&str>>)] = &[
            // The five forms of the review of #1260.
            ("%31%32%37.0.0.1:18123", Err(Some("127.0.0.1"))),
            ("0x7f.1:18123", Err(Some("127.0.0.1"))),
            ("2130706433:18123", Err(Some("127.0.0.1"))),
            ("127.0.0.1?:18123", Err(Some("127.0.0.1"))),
            ("127.0.0.1\\x:18123", Err(Some("127.0.0.1"))),
            // More forms that the WHATWG parse reads in another way.
            ("127.0.0.1#:18123", Err(Some("127.0.0.1"))),
            ("0127.0.0.1:18123", Err(Some("87.0.0.1"))),
            ("127.1:18123", Err(Some("127.0.0.1"))),
            ("0X7F000001:18123", Err(Some("127.0.0.1"))),
            ("127.0.0.1.:18123", Err(Some("127.0.0.1"))),
            ("a.0x:18123", Err(None)),
            ("256.0.0.1:18123", Err(None)),
            ("12\t7.0.0.1:18123", Err(Some("127.0.0.1"))),
            ("127.0.0.1\n:18123", Err(Some("127.0.0.1"))),
            (
                "127\u{ff0e}0\u{ff0e}0\u{ff0e}1:18123",
                Err(Some("127.0.0.1")),
            ),
            (
                "127\u{3002}0\u{3002}0\u{3002}1:18123",
                Err(Some("127.0.0.1")),
            ),
            ("\u{ff43}lickhouse:8123", Err(Some("clickhouse"))),
            ("click\u{ad}house:8123", Err(Some("clickhouse"))),
            ("clickhouse :8123", Err(None)),
            ("xn--a:8123", Err(None)),
            ("[fe80::1%25eth0]:8123", Err(None)),
            ("[fe80::1%eth0]:8123", Err(None)),
            ("clickhouse:65536", Err(None)),
            ("clickhouse:+80", Err(None)),
            ("clickhouse:", Err(Some("clickhouse"))),
            // Accepted: the client dials exactly this host.
            ("127.0.0.1:18123", Ok("127.0.0.1")),
            ("255.255.255.255:65535", Ok("255.255.255.255")),
            ("CLICKHOUSE:8123", Ok("clickhouse")),
            ("ClickHouse.Example.:8123", Ok("clickhouse.example.")),
            ("ch_1-a.internal:8123", Ok("ch_1-a.internal")),
            ("1.2.3.a:8123", Ok("1.2.3.a")),
            ("clickhouse", Ok("clickhouse")),
            ("[::FFFF:127.0.0.1]:8123", Ok("::ffff:127.0.0.1")),
            ("[0:0:0:0:0:0:0:1]:8123", Ok("::1")),
            ("[2001:DB8::7]", Ok("2001:db8::7")),
        ];
        // User info that holds `@`, `:`, `?`, `#` and `\`: the host is after the last `@`.
        let hostile_users = [
            (
                "bigbrotr:p@ss@evil.example:1",
                "127.0.0.1:18123",
                Ok("127.0.0.1"),
            ),
            ("u%40x:p%3A?#\\", "clickhouse:8123", Ok("clickhouse")),
        ];
        let rows = cases
            .iter()
            .map(|(authority, want)| ("bigbrotr:s3cret", *authority, *want));
        for (userinfo, authority, want) in rows.chain(hostile_users) {
            let url = format!("http://{userinfo}@{authority}/db");
            match (super::engine_hosts(&url, pg), want) {
                (Ok(hosts), Ok(host)) => {
                    assert_eq!(
                        hosts.first().map(String::as_str),
                        Some(host),
                        "{authority:?}"
                    );
                    let (ch, _) = super::parse_urls(&url, pg).unwrap();
                    let dialed = client_host(&super::clickhouse_client(&ch));
                    assert!(
                        dialed.as_deref().is_some_and(|d| same_host(d, host)),
                        "{authority:?}: the client dials {dialed:?}"
                    );
                }
                (Err(e1), Err(reads)) => {
                    let Err(e2) = super::Store::connect(&url, pg).await else {
                        panic!("{authority:?}: connect accepts it");
                    };
                    let (
                        super::Error::Url {
                            engine: g1,
                            reason: r1,
                        },
                        super::Error::Url {
                            engine: g2,
                            reason: r2,
                        },
                    ) = (&e1, &e2)
                    else {
                        panic!("{authority:?}: want Error::Url from both");
                    };
                    assert_eq!((g1, r1), (&super::Engine::ClickHouse, r2), "{authority:?}");
                    assert_eq!(g2, &super::Engine::ClickHouse);
                    let raw = clickhouse::Client::default().with_url(format!("http://{authority}"));
                    assert_eq!(client_host(&raw).as_deref(), reads, "{authority:?}");
                }
                (got, _) => panic!(
                    "{authority:?}: engine_hosts gives {:?}",
                    got.map_err(|e| e.to_string())
                ),
            }
        }
    }

    // Property: for any host text built from the pieces of the hostile forms, engine_hosts either names the host that
    // the client dials, or refuses the URL. Source of truth: the client (`client_host`).
    #[test]
    fn engine_hosts_agrees_with_the_client_on_any_host() {
        use proptest::prelude::*;
        use proptest::strategy::ValueTree;
        // Pieces near an accepted host.
        let near: Vec<&str> =
            "a Z 0 1 9 f 0x 0X . - _ xn-- 255 256 08 1.2.3.4 :: 1:2 ffff ::ffff:1.2.3.4"
                .split(' ')
                .collect();
        // Pieces of the hostile forms: escapes, the ends of a WHATWG host, white space, Unicode dots and letters.
        let mut hostile: Vec<&str> = "% %31 %2e %25 ? # \\ / @ : [ ] + x 7 0x7f 4294967295 xn--a"
            .split(' ')
            .collect();
        hostile.extend([
            "\t", "\n", " ", "\u{0}", "\u{ad}", "\u{ff0e}", "\u{3002}", "\u{ff41}", "\u{e9}",
        ]);
        hostile.extend(&near);
        let host = prop_oneof![
            proptest::collection::vec(proptest::sample::select(near), 1..6),
            proptest::collection::vec(proptest::sample::select(hostile), 0..7),
        ]
        .prop_map(|v| v.concat());
        let port = proptest::sample::select(&["", ":18123", ":", ":65536", ":0x50", ":1:2"][..]);
        let any = (host, any::<bool>(), port).prop_map(|(host, bracket, port)| match bracket {
            true => format!("[{host}]{port}"),
            false => format!("{host}{port}"),
        });
        let pg = "postgresql://u@postgres/db";
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        let mut accepted = 0;
        for _ in 0..50_000 {
            let authority = any.new_tree(&mut runner).unwrap().current();
            let url = format!("http://u:s3cret@{authority}/db");
            let Ok(hosts) = super::engine_hosts(&url, pg) else {
                continue;
            };
            accepted += 1;
            let (ch, _) = super::parse_urls(&url, pg).unwrap();
            let dialed = client_host(&super::clickhouse_client(&ch));
            assert!(
                dialed.as_deref().is_some_and(|d| same_host(d, &hosts[0])),
                "{authority:?}: engine_hosts {:?}, the client dials {dialed:?}",
                hosts[0]
            );
        }
        // The pieces build accepted hosts too, so the agreement is tested, not only the refusal.
        assert!(accepted > 1_000, "{accepted}");
    }

    // Property: OpsCmd is flattened into StoreCmd, so the tree is `migrate`, then each command of OpsCmd in its
    // order, then `sql`; a new command of lane store-ops changes no line here. Source of truth: the tree of OpsCmd
    // parsed alone.
    #[test]
    fn store_cmd_flattens_ops() {
        let ops = names::<OpsCli>();
        assert!(!ops.is_empty());
        let want: Vec<String> = std::iter::once("migrate".to_owned())
            .chain(ops)
            .chain(["sql".to_owned()])
            .collect();
        assert_eq!(names::<Cli>(), want);
        assert!(matches!(
            Cli::try_parse_from(["bigbrotr", "migrate"]).unwrap().cmd,
            super::StoreCmd::Migrate(_)
        ));
    }
}
