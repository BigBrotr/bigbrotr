//! The bulk statements of the operations in the engine, and their cancel when a `migrate` is announced
//! (docs/spec/deploy.md#upgrade, step 2; docs/spec/flow.md#give-up-order, step 3). Each statement that copies or reads
//! the record in bulk carries a query id of its record database (`Ids`): the `BACKUP` of each piece and the `RESTORE`s
//! that count its rows, the `RESTORE`s and the `CHECK TABLE` of a verify step, the inserts of a rebuild and of the
//! repair of a marked day, the reads of a scrub, those of a discovery pass (`Store::mentions`), and each statement of
//! `crates/jobs` (`Store::job_query` and `Store::job_insert`, the bulk door). The `OPTIMIZE`s of compaction have their
//! ids of docs/spec/data.md#compaction (`compact::query_ids`). The engine goes on with a statement whose client went (a
//! killed maintain), so only an id finds each one.

use std::collections::BTreeSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use clickhouse::insert_formatted::InsertFormatted;

use super::compact;
use crate::client::{Client, Query};
use crate::migrations::Target;
use crate::{Engine, Error, Store, ch_error};

/// The settings profile of the statements of a job, which `migrate` writes: the workload `jobs`, a memory limit and the
/// spill to disk (docs/spec/flow.md#jobs-limits).
const PROFILE: &str = "bb_jobs";

/// `ch` for the `SELECT`s and the `INSERT … SELECT`s of a job: each one runs under the limits of `PROFILE`, or of the
/// profile that `ch` names (`TempDb::store_limited`). The settings of a client reach the engine in no order, so a
/// statement with a memory limit of its own names it in its text, which the engine reads last. A `BACKUP`, a `RESTORE`
/// and an `OPTIMIZE` go on the client of the store: the engine runs them outside the query, where no setting of it
/// reaches.
pub(crate) fn limited(ch: &Client) -> Client {
    match ch.get_setting("profile") {
        Some(_) => ch.clone(),
        None => ch.clone().with_setting("profile", PROFILE),
    }
}

/// The query ids of the bulk statements of one record database: `bulk:<database>:<kind>.<16 hex digits>`, random per
/// statement. The engine refuses a query with the id of a running one (code 216), and two runs can send the same kind
/// at once: a `bigbrotr scrub` beside maintain's sample. A kind holds no `:`, so the ids of a database named
/// `<database>:<more>` are not these.
#[derive(Clone, Debug)]
pub(crate) struct Ids {
    database: String,
}

impl Ids {
    pub(crate) fn new(database: &str) -> Ids {
        Ids {
            database: database.to_owned(),
        }
    }

    /// The ids of the database of `ch`.
    pub(crate) async fn of(ch: &Client) -> Result<Ids, Error> {
        let database: String = ch
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the name of the database"))?;
        Ok(Ids::new(&database))
    }

    /// `bulk:<database>:`, the start of each id.
    fn prefix(&self) -> String {
        format!("bulk:{}:", self.database)
    }

    /// `query` with a new id of `kind`.
    pub(crate) fn tag(&self, query: Query, kind: &str) -> Query {
        query.with_setting("query_id", self.next(kind))
    }

    /// What each id of `kind` begins with.
    pub(crate) fn each(&self, kind: &str) -> String {
        format!("{}{kind}.", self.prefix())
    }

    /// A new id of `kind`.
    fn next(&self, kind: &str) -> String {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = RandomState::new().hash_one(NEXT.fetch_add(1, Ordering::Relaxed));
        format!("{}{n:016x}", self.each(kind))
    }
}

/// The statements of one step of the jobs that wrote to the disk what their memory did not hold.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct Spill {
    /// The kind of their ids.
    pub step: String,
    pub statements: u64,
    /// All the statements of the step in the same time.
    pub of: u64,
    /// What they wrote, compressed.
    pub bytes: u64,
}

impl Store {
    /// The steps with a spill among the bulk statements that ended from `from` to before `to`, by the clock of the
    /// engine, the largest first. A cut that is too large does not fail when it spills, so nothing else tells of it.
    pub async fn spills(&self, from: SystemTime, to: SystemTime) -> Result<Vec<Spill>, Error> {
        let failed = || ch_error("read the spills of the jobs");
        let ch = self.clickhouse();
        // The log is written some seconds late.
        let flush = ch.query("SYSTEM FLUSH LOGS query_log").execute().await;
        flush.map_err(failed())?;
        let prefix = Ids::new(self.job_database()?).prefix();
        let [from, to] = [from, to].map(|at| {
            let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
            i64::try_from(at.as_micros()).unwrap_or(i64::MAX)
        });
        ch.query(
            "SELECT substring(query_id, length({prefix:String}) + 1, length(query_id) - length({prefix:String}) - 17) AS step, \
             countIf(spilled > 0) AS statements, count() AS of, sum(ProfileEvents['ExternalProcessingCompressedBytesTotal'] AS spilled) AS bytes \
             FROM system.query_log \
             WHERE event_date >= toDate(fromUnixTimestamp64Micro({from:Int64})) \
               AND event_time_microseconds >= fromUnixTimestamp64Micro({from:Int64}) \
               AND event_time_microseconds < fromUnixTimestamp64Micro({to:Int64}) \
               AND type != 'QueryStart' AND startsWith(query_id, {prefix:String}) \
             GROUP BY step HAVING bytes > 0 ORDER BY bytes DESC, step",
        )
        .param("prefix", &prefix)
        .param("from", from)
        .param("to", to)
        .fetch_all()
        .await
        .map_err(failed())
    }

    /// The bulk door of `crates/jobs`, its one path to ClickHouse (docs/spec/flow.md#jobs-limits,
    /// docs/spec/code.md#dependency-rules rule 7): the statement `sql` under the limits of a job, with a new bulk id of
    /// `kind`, `bulk:<database>:<kind>.<16 hex digits>`, so `bulk::cancel` finds it when a `migrate` is announced. The
    /// caller binds its values and runs it. A `kind` is one or more of `[a-z0-9_.-]`: with a `:` the cancel would
    /// not find its ids, and an empty kind says nothing. Any other kind is refused before a statement exists, with an
    /// error that names it. The database is the one of the store's URL: a URL with no database runs in the default
    /// database of its user, whose name the store does not know without a query, so such a store is refused as a
    /// configuration error (exit 2).
    pub fn job_query(&self, sql: &str, kind: &str) -> Result<Query, Error> {
        let ids = self.job_ids(kind)?;
        Ok(ids.tag(limited(self.clickhouse()).query(sql), kind))
    }

    /// The bulk door for the bytes of a file: `sql` is an `INSERT INTO … FORMAT <name>`, and `body` sends the bytes from
    /// the first one, again when ClickHouse refused the statement for want of a place. The limits, the id, the `kind` and
    /// the refusals of a kind are those of `job_query`.
    pub async fn job_insert<T, F: Future<Output = Result<T, clickhouse::error::Error>>>(
        &self,
        sql: &str,
        kind: &str,
        mut body: impl FnMut(InsertFormatted) -> F,
    ) -> Result<T, Error> {
        let ids = self.job_ids(kind)?;
        let client = limited(self.clickhouse());
        let send = || {
            let insert = client.unplaced().insert_formatted_with(sql);
            body(insert.with_setting("query_id", ids.next(kind)))
        };
        let sent = client.sent(send).await;
        sent.map_err(ch_error(format!("run the job statement {kind}")))
    }

    /// `sql` of a job that reads the views `bb.*`, with their names in the database of this store
    /// (`migrations::Target::statement`).
    pub fn job_views(&self, sql: &str) -> Result<String, Error> {
        let target = Target {
            database: self.job_database()?.to_owned(),
            reads_threads: 1,
        };
        Ok(target.statement(sql))
    }

    /// The ids of the statements of `kind` in the database of this store.
    pub(crate) fn job_ids(&self, kind: &str) -> Result<Ids, Error> {
        if kind.is_empty()
            || !kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        {
            return Err(Error::ClickHouse {
                at: format!("open a job statement of kind {kind:?}"),
                source: clickhouse::error::Error::InvalidParams(
                    "a kind is one or more of [a-z0-9_.-], so the cancel of a migrate finds its id"
                        .into(),
                ),
            });
        }
        Ok(Ids::new(self.job_database()?))
    }

    fn job_database(&self) -> Result<&str, Error> {
        self.clickhouse_url()
            .database
            .as_deref()
            .ok_or(Error::Url {
                engine: Engine::ClickHouse,
                reason: "it names no database, which the id of a job statement names (http://host:8123/bigbrotr)",
            })
    }
}

/// True when the engine answered that it cancelled the statement (code 394, `QUERY_WAS_CANCELLED`): a `KILL QUERY`,
/// never a fault of the data. A step that reads a failed `RESTORE` as a damaged piece asks this first, so a cancel never
/// starts a new base, writes a failed proof or sends another statement.
pub(crate) fn cancelled(e: &clickhouse::error::Error) -> bool {
    matches!(e, clickhouse::error::Error::BadResponse(text) if text.starts_with("Code: 394."))
}

/// Cancels every bulk statement of the record database of `store` that its ClickHouse user runs, those of a killed run
/// of that user included, and returns when none runs: the number of statements cancelled. Each round is one
/// `KILL QUERY ... SYNC`, which waits until each statement it finds has ended; a statement whose request was on its way
/// at the kill is cancelled by the next round, and a round that finds none ends the cancel. The run of a cancelled
/// statement gets the engine's code 394, and the jobs `locators` and `marked_days` then go on with the next table or
/// day: the caller stops its jobs first, and starts none until this returns (docs/spec/deploy.md#upgrade). maintain and
/// the backup commands are the one user `admin`, so a `bigbrotr backup run` on the same database is cancelled too. A
/// statement of another user never is: a user that can choose a query id can neither make this kill its statements nor
/// keep it running. It needs `SELECT` on `system.processes`, which `admin` has; another user gets the engine's
/// `ACCESS_DENIED`, never 0. A statement that the engine cannot cancel (`cant_cancel`) is an error that names it, since
/// each next round would find it again.
pub async fn cancel(store: &Store) -> Result<u64, Error> {
    // ClickHouse takes a `KILL QUERY` also when it takes no other statement, and the statements to cancel can hold every
    // place of this client, so it goes out beside them.
    let ch = store.clickhouse().unplaced();
    let ids = match store.job_database() {
        Ok(database) => Ids::new(database),
        Err(_) => Ids::of(store.clickhouse()).await?,
    };
    let compact = compact::query_ids(&ids.database);
    let prefix = ids.prefix();
    // The first byte after the prefix, counted from 1 as `position` counts.
    let after = u64::try_from(prefix.len()).unwrap_or(u64::MAX) + 1;
    let mut cancelled = BTreeSet::new();
    loop {
        // As text: a KILL that finds no statement answers with no bytes at all, not even the header of a typed read.
        let answer = ch
            .query(
                "KILL QUERY WHERE user = currentUser() \
                 AND (startsWith(query_id, ?) AND position(query_id, ':', ?) = 0 OR has(?, query_id)) SYNC",
            )
            .bind(&prefix)
            .bind(after)
            .bind(&compact)
            .fetch_bytes("TSV")
            .map_err(ch_error("cancel the bulk statements"))?
            .collect()
            .await
            .map_err(ch_error("cancel the bulk statements"))?;
        if answer.is_empty() {
            return Ok(u64::try_from(cancelled.len()).unwrap_or(u64::MAX));
        }
        // kill_status, query_id, user, query; TSV escapes each tab and line break inside a field.
        for row in String::from_utf8_lossy(&answer).lines() {
            let mut fields = row.split('\t');
            let (status, id) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
            if status == "cant_cancel" {
                return Err(Error::ClickHouse {
                    at: format!("cancel the bulk statement {id}"),
                    source: clickhouse::error::Error::BadResponse(
                        "KILL QUERY answered cant_cancel: the engine cannot cancel it".to_owned(),
                    ),
                });
            }
            cancelled.insert(id.to_owned());
        }
    }
}
