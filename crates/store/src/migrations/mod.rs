//! `migrate`: the numbered SQL files of `migrations/` applied once each, in order, and recorded in the ledger
//! `schema_migrations` of each engine (docs/spec/data.md#migrations, docs/spec/cli.md#migrate).
//!
//! The binary embeds the files, so an installer needs no source. Until the tag `1.0.0` each engine has one file,
//! which a schema change edits in place; from that tag a file is never edited after it merges
//! (docs/spec/data.md#fold). The ledger keeps the fingerprint of each applied file (`fingerprint`), and a ledger that
//! differs from the files of this binary, or that names a version above the last one it knows, is refused before
//! anything is applied: so is a database that an earlier content of a file made. Two files of ClickHouse are no part of that
//! ledger: a table that can be counted again is made new when its statement changed (`statistics`), and what keeps no row
//! runs again whole (`views`).
//!
//! Two versions never write at the same time (docs/spec/deploy.md#upgrade): with a migration pending, `migrate`
//! checks the backup before it, writes the announcement, takes the schema lock in exclusive mode once every role has
//! released its shared hold (`lock`), applies, and deletes the announcement. Each run that applies, also with nothing
//! pending, ends with the three steps that no file can hold, and each writes only when it has something to change: the
//! clean-stop mark of a database where collect never ran (docs/spec/data.md#postgresql), the table `kinds` when its
//! rows are not those of this build (`kinds`), and the `done` row of a heavy migration with nothing to rewrite
//! (`rewrite`).

mod cmd;
pub(crate) mod fingerprint;
mod kinds;
mod limits;
mod lock;
pub mod reader;
pub mod rewrite;
pub mod schema;
pub mod secret;
mod statistics;
pub mod users;
mod views;

use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::kinds::{LINES, Line, RESTRICTED};
use serde::{Deserialize, Serialize};

pub use self::cmd::{
    Applied, BackupCheck, BackupResult, FileState, MigrateCmd, MigrateDoc, MigrateFormat, Planned,
    Rewrite, SchemaAfter,
};
pub use self::limits::{Machine, most_statements};
pub(crate) use self::lock::SCHEMA;
pub use self::lock::{SCHEMA_WAIT, SchemaLock, announcement};
use self::statistics::Change;
pub use self::statistics::{Reads, STATISTICS};
pub(crate) use self::statistics::{columns_now as statistics_columns, kept_columns};
pub use self::views::{VIEWS, view};
use crate::chain::{Clock, Wall};
use crate::client::Client;
use crate::coordination::Coordination;
use crate::disk_sync::set_form;
use crate::ops::backup::target::Target as BackupTarget;
use crate::pg::Again;
use crate::pg::rows::collect_stop;
use crate::reach::NOW;
use crate::{Engine, Error, Store, ch_error, clickhouse_at, pg_error};

/// One file `migrations/<engine>/NNNN_<name>.sql`.
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

// docs/spec/data.md#migrations.
/// What a file declares in its first line, `-- online` or `-- heavy`. A heavy file rewrites old data of ClickHouse:
/// `migrate` applies the part before its line `-- rewrite`, and the statements after it wait for `migrate
/// --confirm=<its full name>`; maintain runs them (`rewrite`). A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Online,
    Heavy,
}

/// The line of a heavy file after which its rewrite starts.
const REWRITE: &str = "-- rewrite";

impl Migration {
    /// `NNNN_<name>`: the name that `--dry-run` prints and `--confirm` takes.
    pub fn full_name(&self) -> String {
        format!("{:04}_{}", self.version, self.name)
    }

    /// The file name, `NNNN_<name>.sql`.
    pub fn file(&self) -> String {
        format!("{}.sql", self.full_name())
    }

    /// The fingerprint of the ledger.
    pub fn sha256(&self) -> String {
        fingerprint::of(self.sql)
    }

    /// `Heavy` when the first line is `-- heavy`; any other file is `Online`. The test `rewriting_alter_is_declared_heavy`
    /// holds each file of this binary to one of the two lines.
    pub fn kind(&self) -> Kind {
        match self.sql.lines().next().map(str::trim_end) {
            Some("-- heavy") => Kind::Heavy,
            _ => Kind::Online,
        }
    }

    /// The part that `migrate` applies, and the rewrite: an online file is all schema; a heavy file is cut at its line
    /// `-- rewrite`.
    pub fn parts(&self) -> (&'static str, Option<&'static str>) {
        if self.kind() == Kind::Online {
            return (self.sql, None);
        }
        let mut at = 0;
        for line in self.sql.split_inclusive('\n') {
            if line.trim_end() == REWRITE {
                return (&self.sql[..at], Some(&self.sql[at + line.len()..]));
            }
            at += line.len();
        }
        (self.sql, None)
    }
}

/// The numbered files of `migrations/clickhouse/`, in order: until the tag `1.0.0` the one file of the tables, which a
/// schema change edits in place (docs/spec/data.md#fold). The test `list_equals_directory` checks it against the folder.
pub const CLICKHOUSE: &[Migration] = &[Migration {
    version: 1,
    name: "record",
    sql: include_str!("../../../../migrations/clickhouse/0001_record.sql"),
}];

/// The files of `migrations/postgres/`, in order.
pub const POSTGRES: &[Migration] = &[Migration {
    version: 1,
    name: "record",
    sql: include_str!("../../../../migrations/postgres/0001_record.sql"),
}];

/// The migrations that one run knows: the files of this binary, or in a test those and a file of the test after them.
#[derive(Clone, Copy, Debug)]
pub struct Files<'a> {
    pub clickhouse: &'a [Migration],
    pub postgres: &'a [Migration],
    /// What runs after the ClickHouse files, `STATISTICS`, then `VIEWS`. None: not all of them are here, as in a restore
    /// of an earlier schema, whose next `migrate` runs it.
    pub statistics: Option<&'a str>,
    pub views: Option<&'a str>,
}

impl<'a> Files<'a> {
    /// Those of this binary.
    pub fn binary() -> Files<'static> {
        Files {
            clickhouse: CLICKHOUSE,
            postgres: POSTGRES,
            statistics: Some(&STATISTICS),
            views: Some(&VIEWS),
        }
    }

    pub fn of(self, engine: Engine) -> &'a [Migration] {
        match engine {
            Engine::ClickHouse => self.clickhouse,
            Engine::Postgres => self.postgres,
        }
    }

    fn last(self, engine: Engine) -> u32 {
        self.of(engine).last().map_or(0, |m| m.version)
    }
}

pub fn list(engine: Engine) -> &'static [Migration] {
    Files::binary().of(engine)
}

/// What a role and a command say while a migration waits, or a table of the statistics is that of another build, which can
/// be a later one too.
pub const OTHER_SCHEMA: &str = "the schema is not the one of this binary";

/// `Apply` applies what is pending with the `Options::new` of a run with no backup target (the test kit); `Check` only
/// reads the ledgers, also after the connection of the store ended, so a role refuses a schema it does not know before
/// it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Apply,
    Check,
}

/// What was pending: applied by `Apply`, still pending after `Check`.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// A numbered file.
    File {
        engine: Engine,
        version: u32,
        name: &'static str,
    },
    /// The tables of `STATISTICS` that changed.
    Statistics,
    /// The file of the views, `VIEWS`.
    Views,
}

impl Step {
    /// The file `of` of `engine`.
    pub(crate) fn is(&self, engine: Engine, of: &Migration) -> bool {
        matches!(self, Step::File { engine: e, version, .. } if (*e, *version) == (engine, of.version))
    }
}

/// The ledger tables of docs/spec/data.md#migrations. They are no migration: the first migration needs them.
const LEDGER_CLICKHOUSE: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
  version UInt32 CODEC(LZ4),
  name    String CODEC(LZ4),
  sha256  FixedString(64) CODEC(LZ4),
  applied DateTime64(3) CODEC(LZ4)
) ENGINE = MergeTree ORDER BY version
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1";

const LEDGER_POSTGRES: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
  version integer PRIMARY KEY,
  name    text NOT NULL,
  sha256  char(64) NOT NULL,
  applied timestamptz NOT NULL
)";

/// `pg_advisory_lock` key of `migrate`, "bbmigrat": two `migrate` of one installation never interleave, and a role
/// takes an announcement as live only while a `migrate` holds this key (`SchemaLock::announced`). An advisory lock
/// belongs to one database, so test databases never wait for each other.
pub(crate) const LOCK: i64 = 0x6262_6d69_6772_6174;

/// How a run reads its backup target.
pub type TargetOf<'a> = dyn Fn() -> Result<BackupTarget, Error> + Sync + 'a;

/// What one run of `migrate` does besides the engines.
pub struct Options<'a> {
    pub files: Files<'a>,
    /// The tables of the statistics that are counted again with those that they read; none: the database is new.
    pub reads: Reads<'a>,
    /// The kind registry that the table `kinds` holds after the run.
    pub kinds: &'a [Line],
    /// `--dry-run`: read what is pending and print it; write nothing.
    pub dry_run: bool,
    /// `--confirm=<migration>`: consent to the rewrite of this heavy migration.
    pub confirm: Option<&'a str>,
    /// The target of `BIGBROTR_BACKUP_URL`, read only when the backup check needs it, so a target that cannot be read
    /// fails no run with nothing pending; `None`: no target, so no backup check.
    pub backup: Option<&'a TargetOf<'a>>,
    /// `--no-backup`: apply without the backup `pre-<release>`; a rollback is then impossible.
    pub no_backup: bool,
    /// The version of this binary: the backup before its migrations has the tag `pre-<release>`, with no suffix
    /// (`pre-0.2.0` for `0.2.0-next`).
    pub release: &'a str,
    /// `restore` runs the files on empty engines: the `job` rows of the backup say which rewrite is done, so the run
    /// writes none.
    pub restore: bool,
    /// The longest wait for the schema lock in exclusive mode.
    pub wait: Duration,
    pub clock: &'a dyn Clock,
}

impl Options<'static> {
    /// The files and the kind registry of this binary, no backup target, no flag, `SCHEMA_WAIT` on the wall clock.
    pub fn new() -> Options<'static> {
        Options {
            files: Files::binary(),
            reads: &[],
            kinds: &LINES,
            dry_run: false,
            confirm: None,
            backup: None,
            no_backup: false,
            release: env!("CARGO_PKG_VERSION"),
            restore: false,
            wait: SCHEMA_WAIT,
            clock: &Wall,
        }
    }
}

impl Default for Options<'static> {
    fn default() -> Options<'static> {
        Options::new()
    }
}

/// One applied file as the ledger records it.
struct Row {
    version: u32,
    name: String,
    sha256: String,
}

/// Returns the steps that were pending, in the order of application: ClickHouse first, then PostgreSQL, each by
/// version, then the statistics and the views.
pub async fn migrate(store: &Store, mode: Mode) -> Result<Vec<Step>, Error> {
    let files = Files::binary();
    match mode {
        Mode::Check => Ok(pending(store, files, On::Any).await?.todo.steps()),
        Mode::Apply => Ok(run_locked(store, &Options::new()).await?.applied.steps()),
    }
}

/// What a run applies.
#[derive(Debug, Default)]
pub(crate) struct Todo<'a> {
    pub(crate) files: Vec<(Engine, &'a Migration)>,
    /// The file of the statistics and what it changes; none when the database has it.
    pub(crate) statistics: Option<(&'a str, Change)>,
    /// The tables of the statistics that are counted again for that.
    pub(crate) counted_again: Vec<String>,
    /// The file of the views; none when the database has it.
    pub(crate) views: Option<&'a str>,
}

impl Todo<'_> {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.statistics.is_none() && self.views.is_none()
    }

    fn steps(&self) -> Vec<Step> {
        let files = self.files.iter().map(|(engine, m)| Step::File {
            engine: *engine,
            version: m.version,
            name: m.name,
        });
        files
            .chain(self.statistics.iter().map(|_| Step::Statistics))
            .chain(self.views.map(|_| Step::Views))
            .collect()
    }

    /// Refuses what would lose a number that no count gives again (`statistics::check`), before anything is changed. A new
    /// database has none, nor the tables that say it.
    async fn check(&mut self, store: &Store, reads: Reads<'_>) -> Result<(), Error> {
        let is_new = self.files.iter().any(|(_, m)| m.version == 1);
        if let Some((file, change)) = self.statistics.as_ref().filter(|_| !is_new) {
            self.counted_again = statistics::check(store, file, reads, change).await?;
        }
        Ok(())
    }

    /// The name of the last step, as the announcement says it.
    fn last(&self) -> String {
        match (self.views, &self.statistics, self.files.last()) {
            (None, None, Some((_, m))) => m.full_name(),
            (None, Some(_), _) => "statistics".to_owned(),
            _ => "views".to_owned(),
        }
    }
}

/// One run of `migrate` with its options: the document that the command prints.
pub async fn run(store: &Store, o: &Options<'_>) -> Result<MigrateDoc, Error> {
    if o.dry_run {
        return cmd::plan(store, o).await;
    }
    let done = run_locked(store, o).await?;
    cmd::doc(store, o, &done).await
}

/// What a run that applies did.
struct Done<'a> {
    applied: Todo<'a>,
    backup: BackupCheck,
}

/// Under the lock of `migrate`: the ledgers, the backup check, then with a migration pending the announcement, the
/// schema lock, the files, and the end of the announcement; then how the inserts are synced, the clean-stop mark of a
/// database where collect never ran, the kinds of this build, the `done` row of each rewrite with nothing to rewrite, and
/// the rewrite that `--confirm` names.
async fn run_locked<'a>(store: &Store, o: &Options<'a>) -> Result<Done<'a>, Error> {
    let pg = store.postgres();
    pg.execute("SELECT pg_advisory_lock($1)", &[&LOCK])
        .await
        .map_err(pg_error("take the migrate lock"))?;
    let done = locked(store, o).await;
    let unlocked = pg.execute("SELECT pg_advisory_unlock($1)", &[&LOCK]).await;
    let done = done?;
    unlocked.map_err(pg_error("release the migrate lock"))?;
    Ok(done)
}

async fn locked<'a>(store: &Store, o: &Options<'a>) -> Result<Done<'a>, Error> {
    lock::clear(store.postgres()).await?;
    let mut todo = pending(store, o.files, On::Lock(store.postgres()))
        .await?
        .todo;
    todo.check(store, o.reads).await?;
    let confirm = o
        .confirm
        .map(|name| cmd::confirmed(o.files, name))
        .transpose()?;
    // The views hold no row and the statistics none that is the only one, so they need no way back but the earlier build.
    let backup = cmd::backup_check(store, o, &todo.files).await?;
    if !todo.is_empty() {
        let pg = store.postgres();
        let announced = lock::announce(pg, todo.last()).await?;
        let mut held = false;
        let applied = async {
            lock::exclusive(pg, o.wait, o.clock).await?;
            held = true;
            apply(store, &mut todo, o.reads).await
        }
        .await;
        let ended = lock::end(pg, announced, held).await;
        applied?;
        ended?;
    }
    set_form(store).await?;
    collect_stop::set_if_never_ran(store.postgres()).await?;
    // The first ClickHouse file makes the table.
    if !o.files.clickhouse.is_empty() {
        kinds::set(store, o.kinds).await?;
    }
    if !o.restore {
        rewrite::settle(store, o.files).await?;
    }
    if let Some(m) = confirm {
        rewrite::queue(store, m).await?;
    }
    Ok(Done {
        applied: todo,
        backup,
    })
}

/// The ledgers as read, and what is pending.
struct Pending<'a> {
    todo: Todo<'a>,
    /// The last version in the ledger of each engine, ClickHouse then PostgreSQL.
    last: [u32; 2],
    /// The versions in the ClickHouse ledger.
    clickhouse: Vec<u32>,
}

/// The PostgreSQL connection on which `pending` reads the ledger.
#[derive(Clone, Copy)]
enum On<'c> {
    /// The connection that holds the lock of the caller, of `migrate` or of the schema: on a new one the read and every
    /// step after it would run with no lock, so an ended connection is an error.
    Lock(&'c tokio_postgres::Client),
    /// The connection of the store, opened again when it ended: a read that takes no lock.
    Any,
}

/// Reads both ledgers and refuses before it applies anything: first a fingerprint that differs, then a newer
/// schema (docs/spec/deploy.md#upgrade).
async fn pending<'a>(store: &Store, files: Files<'a>, on: On<'_>) -> Result<Pending<'a>, Error> {
    // The mark before the ledgers: a reader holds no lock of `migrate`, and a `migrate` that ends between the two reads
    // wrote its ledger row before it took its mark away. So a read that finds no mark is followed by a ledger that has
    // the row, and a new database is never taken for one of another build.
    let (open, tables) = clickhouse_open(store.clickhouse()).await?;
    let postgres = match on {
        On::Lock(pg) => postgres_ledger(pg).await?,
        On::Any => store.postgres_run(Again::Always, postgres_ledger).await?,
    };
    let ledgers = [
        (
            Engine::ClickHouse,
            clickhouse_ledger(store.clickhouse()).await?,
        ),
        (Engine::Postgres, postgres),
    ];
    for (engine, rows) in &ledgers {
        check_fingerprints(files, *engine, rows)?;
    }
    check_half_built(files, &ledgers[0].1, &open, tables)?;
    for (engine, rows) in &ledgers {
        check_known(files, *engine, rows)?;
    }
    let mut todo = Todo::default();
    for (engine, rows) in &ledgers {
        for m in files
            .of(*engine)
            .iter()
            .filter(|m| !rows.iter().any(|r| r.version == m.version))
        {
            todo.files.push((*engine, m));
        }
    }
    if let Some(file) = files.statistics
        && let Some(change) = statistics::change(store.clickhouse(), file).await?
    {
        todo.statistics = Some((file, change));
    }
    if let Some(file) = files.views
        && views::wait(store.clickhouse(), file).await?
    {
        todo.views = Some(file);
    }
    let last = |rows: &[Row]| rows.iter().map(|r| r.version).max().unwrap_or(0);
    Ok(Pending {
        todo,
        last: [last(&ledgers[0].1), last(&ledgers[1].1)],
        clickhouse: ledgers[0].1.iter().map(|r| r.version).collect(),
    })
}

/// No ledger row is above the last migration that this binary knows.
fn check_known(files: Files<'_>, engine: Engine, rows: &[Row]) -> Result<(), Error> {
    let known = files.last(engine);
    match rows.iter().find(|r| r.version > known) {
        Some(r) => Err(Error::Newer {
            engine,
            ledger: r.version,
            known,
        }),
        None => Ok(()),
    }
}

/// Why this binary cannot use the record of the engines, as `migrate` and each role refuse it, or that ClickHouse waits
/// for `migrate` (`Error::Behind`): then a read of its views can fail with an error that names no way on. For a command
/// that says how an installation is or that changes its files, so a ClickHouse that does not answer in `NOW` and a ledger
/// that cannot be read refuse nothing here. `clickhouse`: the URL of a user that reads its ledger.
pub async fn refused(c: &Coordination, clickhouse: Option<&str>) -> Option<Error> {
    let files = Files::binary();
    let checked = |engine, rows: &[Row]| {
        check_fingerprints(files, engine, rows).and_then(|()| check_known(files, engine, rows))
    };
    let postgres = async {
        let rows = c
            .run(Again::Always, |pg| async move {
                let rows = postgres_ledger(&pg).await;
                (pg, rows)
            })
            .await;
        checked(Engine::Postgres, &rows.ok()?).err()
    };
    let clickhouse = async {
        let ch = clickhouse_at(clickhouse?)?;
        let read = async {
            tokio::try_join!(
                clickhouse_open(&ch),
                clickhouse_ledger(&ch),
                statistics::change(&ch, &STATISTICS),
                views::wait(&ch, &VIEWS)
            )
        };
        let ((open, tables), rows, change, waits) =
            tokio::time::timeout(NOW, read).await.ok()?.ok()?;
        let behind = || {
            let what = "the views, the rights or the tables of the statistics in clickhouse are of another build, or \
                        migrate stopped in them";
            Error::Behind {
                details: vec![what.to_owned()],
            }
        };
        checked(Engine::ClickHouse, &rows)
            .and_then(|()| check_half_built(files, &rows, &open, tables))
            .err()
            .or_else(|| (waits || change.is_some()).then(behind))
    };
    let (clickhouse, postgres) = tokio::join!(clickhouse, postgres);
    clickhouse.or(postgres)
}

/// The mark of the ClickHouse file that `migrate` applies now: the comment of the ledger table. ClickHouse has no
/// transaction, so the fingerprint of a file is written before its first statement and taken away after its ledger
/// row: a database that a file left half built is known, and by which content of the file
/// (docs/spec/data.md#migrations, "Run again").
fn mark(m: &Migration) -> String {
    format!("applying {} {}", m.full_name(), m.sha256())
}

/// Writes `mark` as the comment of the ledger table; the empty text takes the mark away. The text is a file name of
/// this binary and hex digits, so it goes into the statement as it is.
async fn set_mark(ch: &Client, mark: &str) -> Result<(), Error> {
    ch.query_raw(&format!(
        "ALTER TABLE schema_migrations MODIFY COMMENT '{mark}'"
    ))
    .execute()
    .await
    .map_err(ch_error("write the mark of the ClickHouse file"))
}

/// The mark of the ClickHouse ledger, empty with none, and the number of the tables of the database but its ledgers.
async fn clickhouse_open(ch: &Client) -> Result<(String, u64), Error> {
    ch.query(
        "SELECT anyIf(comment, name = 'schema_migrations'), \
                countIf(name NOT IN ('schema_migrations', 'schema_views')) \
         FROM system.tables WHERE database = currentDatabase()",
    )
    .fetch_one()
    .await
    .map_err(ch_error("read the mark of the ledger"))
}

/// Refuses a ClickHouse database that another content of a file left half built: a mark with a fingerprint that no
/// file of this binary has, or tables with no ledger row and no mark. The same file goes on: its statements are safe
/// to run again. A mark whose file has its ledger row is of a run that ended before it took the mark away.
fn check_half_built(files: Files<'_>, rows: &[Row], open: &str, tables: u64) -> Result<(), Error> {
    let refused = |name: Option<&str>| {
        let file = name.map_or_else(
            || {
                files
                    .clickhouse
                    .first()
                    .map_or_else(String::new, Migration::file)
            },
            |n| format!("{n}.sql"),
        );
        Err(Error::Changed {
            engine: Engine::ClickHouse,
            file,
        })
    };
    if open.is_empty() {
        return if rows.is_empty() && tables > 0 {
            refused(None)
        } else {
            Ok(())
        };
    }
    if files.clickhouse.iter().any(|m| mark(m) == open) {
        return Ok(());
    }
    refused(open.split(' ').nth(1))
}

/// Every ledger row up to the last known version names a file of this binary, with its name and its SHA-256.
fn check_fingerprints(files: Files<'_>, engine: Engine, rows: &[Row]) -> Result<(), Error> {
    let known = files.last(engine);
    for r in rows.iter().filter(|r| r.version <= known) {
        match files.of(engine).iter().find(|m| m.version == r.version) {
            Some(m) if m.name == r.name && m.sha256() == r.sha256 => {}
            Some(m) => {
                return Err(Error::Changed {
                    engine,
                    file: m.file(),
                });
            }
            None => {
                return Err(Error::Changed {
                    engine,
                    file: format!("{:04}_{}.sql", r.version, r.name),
                });
            }
        }
    }
    Ok(())
}

/// Runs what `todo` has, and asks nothing of an engine that has nothing there.
pub(crate) async fn apply(
    store: &Store,
    todo: &mut Todo<'_>,
    reads: Reads<'_>,
) -> Result<(), Error> {
    let of = |engine| todo.files.iter().any(|(e, _)| *e == engine);
    let mut target = Target {
        database: String::new(),
        reads_threads: 0,
    };
    if of(Engine::ClickHouse) || todo.statistics.is_some() || todo.views.is_some() {
        let ch = store.clickhouse();
        ch.query_raw(LEDGER_CLICKHOUSE)
            .execute()
            .await
            .map_err(ch_error("create the ledger"))?;
        target = Target::of(ch).await?;
    }
    if of(Engine::Postgres) {
        store
            .postgres()
            .batch_execute(LEDGER_POSTGRES)
            .await
            .map_err(pg_error("create the ledger"))?;
    }
    for (engine, m) in &todo.files {
        match engine {
            Engine::ClickHouse => apply_clickhouse(store, m, &target).await?,
            Engine::Postgres => apply_postgres(store, m).await?,
        }
    }
    if let Some((file, _)) = &todo.statistics {
        todo.counted_again = statistics::apply(store, file, reads, &target).await?;
    }
    match todo.views {
        Some(file) => views::apply(store, file, &target).await,
        None => Ok(()),
    }
}

/// `sql` with what this build writes into it: the hidden kinds, `RESTRICTED`, because the engine takes no query parameter
/// in a column or a row policy. Every fingerprint is of this text (docs/spec/data.md#fingerprint).
fn filled(sql: &str) -> String {
    let kinds = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
    sql.replace("{restricted_kinds}", &kinds)
}

/// A quarter of the cores, at least 1, from the CPU slots of `reads`, which are half of them: the slots of the
/// anonymous reads (docs/spec/api.md#sql-limits) and those of the jobs (docs/spec/flow.md#jobs-limits).
fn quarter_threads(reads: u64) -> u64 {
    (reads / 2).max(1)
}

/// What a ClickHouse statement needs from the engine that runs it: the database of the engine URL, and the
/// `max_concurrent_threads` of the workload `reads`, half the cores of the host (docs/spec/api.md#sql-limits).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub database: String,
    pub reads_threads: u64,
}

impl Target {
    /// The current database of `ch` and the cores of its host. The default of `max_threads` is `auto(<cores>)`: the
    /// cores the server uses, its container limit included, whatever a profile or a session sets.
    pub async fn of(ch: &Client) -> Result<Target, Error> {
        let (database, cores): (String, u64) = ch
            .query(
                "SELECT currentDatabase(), toUInt64(extract(default, '[0-9]+')) FROM system.settings \
                 WHERE name = 'max_threads'",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the database name and the cores"))?;
        Ok(Target {
            database,
            reads_threads: (cores / 2).max(1),
        })
    }

    /// `statement` as this engine runs it. A file names no database for its own objects, but a name inside a string,
    /// such as the source query of a dictionary, is read in another session that has no current database: there
    /// the file writes `bigbrotr.`, and a test database puts its own name in its place. The views of the database
    /// `bigbrotr` are in the database `bb`; a test database D has no `bb` of its own, so its views are in D with the
    /// prefix `bb_` (`bb.event` is `D.bb_event`, the database `bb` is D), and the drop of D removes them with their
    /// grants. `{reads_threads:UInt64}` and `{quarter_threads:UInt64}` become the numbers, because the engine takes no
    /// query parameter in `SETTINGS`.
    pub fn statement(&self, statement: &str) -> String {
        let database = &self.database;
        let text = filled(statement)
            .replace("bigbrotr.", &format!("{database}."))
            .replace("{reads_threads:UInt64}", &self.reads_threads.to_string())
            .replace(
                "{quarter_threads:UInt64}",
                &quarter_threads(self.reads_threads).to_string(),
            );
        if database == "bigbrotr" {
            return text;
        }
        let word = |c: Option<&u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
        let b = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (i, _) in text.match_indices("bb") {
            if word(i.checked_sub(1).and_then(|j| b.get(j))) || word(b.get(i + 2)) {
                continue;
            }
            out.push_str(&text[last..i]);
            if b.get(i + 2) == Some(&b'.') {
                out.push_str(&format!("{database}.bb_"));
                last = i + 3;
            } else {
                out.push_str(database);
                last = i + 2;
            }
        }
        out.push_str(&text[last..]);
        out
    }

    /// Where the views are: the database `bb` for the database `bigbrotr`, else this database with the prefix `bb_`
    /// (`statement`).
    pub fn views(&self) -> (&str, &str) {
        if self.database == "bigbrotr" {
            ("bb", "")
        } else {
            (&self.database, "bb_")
        }
    }

    /// `text` that `statement` wrote into this engine, such as a view comment, with the names as the file wrote them:
    /// `D.bb_` is `bb.`, `D.` is `bigbrotr.` and `D` is `bb` in a test database D. So a test database gives the text of
    /// the database `bigbrotr`.
    pub fn written(&self, text: &str) -> String {
        let database = &self.database;
        if database == "bigbrotr" {
            return text.to_owned();
        }
        text.replace(&format!("{database}.bb_"), "bb.")
            .replace(&format!("{database}."), "bigbrotr.")
            .replace(database.as_str(), "bb")
    }
}

/// The statements that replace an object which the reads in flight hold: the CPU resource and the workloads.
const REPLACES: [&str; 2] = ["CREATE OR REPLACE RESOURCE", "CREATE OR REPLACE WORKLOAD"];

/// Runs `sql`, a statement of a ClickHouse file as `Target::statement` gives it. The resource or a workload that the
/// engine holds with this same definition stays as it is: also a replace that changes nothing and the reads in flight
/// wait for each other, for seconds, and a read can end by its time limit (docs/spec/data.md#global-objects). The
/// engine compares: `create_query` is the statement in its own formatting.
async fn run_statement(store: &Store, sql: &str) -> Result<(), clickhouse::error::Error> {
    let ch = store.clickhouse();
    if REPLACES.iter().any(|r| code(sql).starts_with(r)) {
        let held: u64 = ch
            .query(
                "SELECT count() FROM (SELECT create_query FROM system.resources \
                 UNION ALL SELECT create_query FROM system.workloads) \
                 WHERE create_query = replaceOne(formatQuerySingleLine(?), 'CREATE OR REPLACE ', 'CREATE ')",
            )
            .bind(sql)
            .fetch_one()
            .await?;
        if held > 0 {
            return Ok(());
        }
    }
    ch.query_raw(sql)
        // A user that the file creates takes the password of the engine URL (docs/spec/code.md#isolation).
        .param("password", &store.ch_password)
        .execute()
        .await
}

/// A statement without its comment lines, trimmed.
fn code(statement: &str) -> String {
    let lines: Vec<&str> = statement
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect();
    lines.join(" ").trim().to_owned()
}

/// ClickHouse has no transaction: the statements run one by one, and the ledger row is written after the last, so
/// a file that stopped half way is not recorded as applied. Each statement of a file is safe to run again
/// (`CREATE TABLE IF NOT EXISTS`, `CREATE MATERIALIZED VIEW IF NOT EXISTS`), so the next `migrate` runs the file again
/// whole and writes its row (docs/spec/data.md#migrations; the test
/// `migrate::stopped_file_finishes`). Only the same file goes on: its mark, written before the first statement, holds
/// its fingerprint, and `pending` refuses a database that another content left half built (`check_half_built`).
async fn apply_clickhouse(store: &Store, m: &Migration, target: &Target) -> Result<(), Error> {
    let ch = store.clickhouse();
    set_mark(ch, &mark(m)).await?;
    // A heavy file: its schema part only; the rewrite waits for `--confirm` (`Migration::parts`).
    for (i, statement) in statements(m.parts().0).into_iter().enumerate() {
        run_statement(store, &target.statement(statement))
            .await
            .map_err(ch_error(format!(
                "migrations/clickhouse/{} statement {}",
                m.file(),
                i + 1
            )))?;
    }
    ch.query_raw(
        "INSERT INTO schema_migrations (version, name, sha256, applied) \
         VALUES ({version:UInt32}, {name:String}, {sha256:String}, fromUnixTimestamp64Milli({applied:Int64}))",
    )
    .param("version", m.version)
    .param("name", m.name)
    .param("sha256", m.sha256())
    .param("applied", clock::now_ms())
    .execute()
    .await
    .map_err(ch_error(format!(
        "ledger row of migrations/clickhouse/{}",
        m.file()
    )))?;
    set_mark(ch, "").await
}

/// One transaction: the file and its ledger row commit together or not at all.
async fn apply_postgres(store: &Store, m: &Migration) -> Result<(), Error> {
    let pg = store.postgres();
    let at = format!("migrations/postgres/{}", m.file());
    // The ledger column is a PostgreSQL integer.
    let version = i32::try_from(m.version).map_err(|_| Error::Changed {
        engine: Engine::Postgres,
        file: m.file(),
    })?;
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error(at.clone()))?;
    let done = async {
        pg.batch_execute(m.parts().0).await?;
        pg.execute(
            "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES ($1, $2, $3, $4)",
            &[&version, &m.name, &m.sha256(), &clock::now()],
        )
        .await?;
        pg.batch_execute("COMMIT").await
    }
    .await;
    if done.is_err() {
        // The session must leave the failed transaction: the lock is released on it next.
        let _ = pg.batch_execute("ROLLBACK").await;
    }
    done.map_err(pg_error(at))
}

async fn clickhouse_ledger(ch: &Client) -> Result<Vec<Row>, Error> {
    let exists: u64 = ch
        .query("SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'schema_migrations'")
        .fetch_one()
        .await
        .map_err(ch_error("read the ledger"))?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(u32, String, String)> = ch
        .query(
            "SELECT version, name, CAST(sha256 AS String) FROM schema_migrations ORDER BY version",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the ledger"))?;
    Ok(rows
        .into_iter()
        .map(|(version, name, sha256)| Row {
            version,
            name,
            sha256,
        })
        .collect())
}

async fn postgres_ledger(pg: &tokio_postgres::Client) -> Result<Vec<Row>, Error> {
    let exists: bool = pg
        .query_one("SELECT to_regclass('schema_migrations') IS NOT NULL", &[])
        .await
        .map_err(pg_error("read the ledger"))?
        .get(0);
    if !exists {
        return Ok(Vec::new());
    }
    let rows = pg
        .query(
            "SELECT version, name, sha256 FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .map_err(pg_error("read the ledger"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let version: i32 = row.get(0);
        let name: String = row.get(1);
        // A negative version is no file of any binary.
        let Ok(version) = u32::try_from(version) else {
            return Err(Error::Changed {
                engine: Engine::Postgres,
                file: format!("{version}_{name}.sql"),
            });
        };
        out.push(Row {
            version,
            name,
            sha256: row.get(2),
        });
    }
    Ok(out)
}

/// The statements of a ClickHouse file, because its HTTP interface takes one statement per request. The file is
/// cut at each `;` outside a string, a quoted name and a comment; a piece of only comments and blanks is dropped.
pub fn statements(sql: &str) -> Vec<&str> {
    let b = sql.as_bytes();
    let (mut out, mut start, mut i, mut code) = (Vec::new(), 0, 0, false);
    while i < b.len() {
        let comment = fingerprint::comment(&b[i..]);
        if comment > 0 {
            i += comment;
            continue;
        }
        if let Some(quoted) = fingerprint::quoted(&b[i..]) {
            code = true;
            i += quoted;
            continue;
        }
        if b[i] == b';' {
            if code {
                out.push(sql[start..i].trim());
            }
            start = i + 1;
            code = false;
        } else if !b[i].is_ascii_whitespace() {
            code = true;
        }
        i += 1;
    }
    if code {
        out.push(sql[start..].trim());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::statements;

    // Property: a `;` cuts only outside strings, quoted names and comments. Source of truth: the SQL lexical rules
    // of ClickHouse (strings in '', names in "" and ``, -- and /* */ comments), read by hand.
    #[test]
    fn statements_cut_outside_quotes_and_comments() {
        let sql = "-- a; comment\nCREATE TABLE a (x String DEFAULT 'a;b''c\\';d') ENGINE = Log;\n\
                   /* b; */ SELECT `x;y`, \"z;w\" FROM a -- trailing; \n;\n-- only a comment;\n  ;\nSELECT 1";
        assert_eq!(
            statements(sql),
            [
                "-- a; comment\nCREATE TABLE a (x String DEFAULT 'a;b''c\\';d') ENGINE = Log",
                "/* b; */ SELECT `x;y`, \"z;w\" FROM a -- trailing;",
                "SELECT 1",
            ]
        );
    }

    // Property: a statement names the objects of its engine: `bigbrotr.` the database of the URL, `bb` the views,
    // which a test database keeps in itself with the prefix `bb_`, `{reads_threads:UInt64}` the number and
    // `{quarter_threads:UInt64}` half of it; `{restricted_kinds}` the kinds of docs/spec/collect.md#restricted. A name that
    // only holds the letters bb is left alone. Source of truth: the layout of docs/spec/data.md#conventions (databases
    // `bigbrotr` and `bb`), read by hand.
    #[test]
    fn statement_names_the_views_of_its_database() {
        let sql = "CREATE DATABASE IF NOT EXISTS bb; GRANT SELECT ON bb.* TO reader; \
                   CREATE VIEW bb.event AS SELECT dictGet('bigbrotr.canon', 'c', 1) FROM bigbrotr.events \
                   JOIN bb.relay USING (x) SETTINGS profile_bb = 'bb_reader', bbx = abb, workload = 'bb'; \
                   CREATE WORKLOAD reads SETTINGS max_concurrent_threads = {reads_threads:UInt64}; \
                   CREATE WORKLOAD reads_public SETTINGS max_concurrent_threads = {quarter_threads:UInt64}; \
                   CREATE ROW POLICY OR REPLACE p ON bigbrotr.tags USING kind NOT IN ({restricted_kinds}) TO reader";
        let at = |database: &str| {
            super::Target {
                database: database.to_owned(),
                reads_threads: 14,
            }
            .statement(sql)
        };
        assert_eq!(
            at("bigbrotr"),
            sql.replace("{reads_threads:UInt64}", "14")
                .replace("{quarter_threads:UInt64}", "7")
                .replace("{restricted_kinds}", "4, 78, 1059, 30078")
        );
        assert_eq!(
            at("t_1_ab"),
            "CREATE DATABASE IF NOT EXISTS t_1_ab; GRANT SELECT ON t_1_ab.bb_* TO reader; \
             CREATE VIEW t_1_ab.bb_event AS SELECT dictGet('t_1_ab.canon', 'c', 1) FROM t_1_ab.events \
             JOIN t_1_ab.bb_relay USING (x) SETTINGS profile_bb = 'bb_reader', bbx = abb, workload = 't_1_ab'; \
             CREATE WORKLOAD reads SETTINGS max_concurrent_threads = 14; \
             CREATE WORKLOAD reads_public SETTINGS max_concurrent_threads = 7; \
             CREATE ROW POLICY OR REPLACE p ON t_1_ab.tags USING kind NOT IN (4, 78, 1059, 30078) TO reader"
        );
    }

    // Property: `written` gives back the text of the file from what `statement` wrote, in the database `bigbrotr` and
    // in a test database, so a view comment reads the same in both. Source of truth: the text of the file itself.
    #[test]
    fn written_undoes_statement() {
        let comment = "One id is bb.event_by_id; the rows of a day: bigbrotr.checks; the database bb, not abb_x.";
        for database in ["bigbrotr", "t_1_ab"] {
            let target = super::Target {
                database: database.to_owned(),
                reads_threads: 14,
            };
            assert_eq!(
                target.written(&target.statement(comment)),
                comment,
                "{database}"
            );
        }
        let test = super::Target {
            database: "t_1_ab".to_owned(),
            reads_threads: 14,
        };
        assert_eq!(test.views(), ("t_1_ab", "bb_"));
    }

    // Property: no table of the schema has a projection. ClickHouse checks one with its built-in merge settings, so a
    // machine with fewer than 13 merge threads refuses the table, and the shared development engine, which has more,
    // takes it. Source of truth: the refusal of 26.8.73 on a pool of 3 (`DECISIONS.md`).
    #[test]
    fn no_table_has_a_projection() {
        use crate::migrations::{CLICKHOUSE, STATISTICS};

        let files = CLICKHOUSE.iter().map(|file| (file.name, file.sql));
        for (name, sql) in files.chain([("statistics.sql", STATISTICS.as_str())]) {
            let code = sql.lines().map(|l| l.split("--").next().unwrap_or(""));
            let found: Vec<&str> = code
                .filter(|l| l.to_uppercase().contains("PROJECTION"))
                .collect();
            assert!(found.is_empty(), "{name}: {found:?}");
        }
    }

    #[test]
    fn statements_of_an_empty_file() {
        assert!(statements("").is_empty());
        assert!(statements("-- online\n\n/* x */\n").is_empty());
    }
}
