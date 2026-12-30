//! The query ids of the writers of the record (docs/spec/data.md#writer-stopped): the chain ids of collect,
//! `chain:<database>:<table>:<lane>:<token>`, the census ids, `census:<database>:<table>:<token>`, and the import ids,
//! `import:<database>:<run>:<n>:<token>`, with `release:<n>` in the place of `<n>` when maintain sends it. The one code
//! that builds them, stops the inserts that carry one, and counts those that run. The token is the PostgreSQL row
//! `chain_token`, which no ClickHouse user can read, so no other user can hold an id and stop a writer.

use std::collections::BTreeSet;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use super::Lane;
use crate::client::Client;
use crate::pg::Again;
use crate::pg::rows::open_epoch::BodyWriter;
use crate::{Error, Store, ch_error, pg_error};

/// The writer whose inserts carry the ids, and so the first word of each id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// The chain of one lane of collect: the inserts that it waits for with no deadline. Both lanes write a table at
    /// the same time, and two queries with one id cannot run, so the lane is a part of the id.
    Collect(Lane),
    /// The census chain: every insert of a census epoch. The census runs beside collect, so its ids are never those of
    /// collect: each writer would get code 216 for the other's insert.
    Census,
}

impl Form {
    fn word(self) -> &'static str {
        match self {
            Form::Collect(_) => "chain",
            Form::Census => "census",
        }
    }

    /// The tables of the inserts with an id of this form.
    fn tables(self) -> &'static [&'static str] {
        match self {
            Form::Collect(_) => &[
                "relays",
                "hosts",
                "by_arrival",
                "events",
                "sightings",
                "transitions",
                "retention",
                "checks",
                "sessions",
                "samples",
            ],
            Form::Census => &[
                "hosts",
                "relays",
                "docs",
                "certs",
                "ip_info",
                "checks",
                "relay_state_log",
                "alias_tests",
                "rounds",
                "relay_latest",
            ],
        }
    }
}

/// How long the engine may take to stop a query that holds an id: above the longest measured `events` step (33 s).
const STOP_WAIT_MS: u64 = 60_000;

/// The pause between two reads of `unlisted`: the server drops an answered query from its list within milliseconds
/// (listed 9 ms after its start under load, #1518).
const UNLISTED_POLL: std::time::Duration = std::time::Duration::from_millis(2);
/// The least wait for an insert to end: the server lists one for a moment after its answer.
pub(crate) const LISTED: Duration = Duration::from_secs(1);
/// The time between two reads of `bodies_end`.
const BODIES_POLL: Duration = Duration::from_millis(100);

/// The ClickHouse error name of code 216: a query with this id runs, of this user or of another one.
const HELD: &str = "(QUERY_WITH_SAME_ID_IS_ALREADY_RUNNING)";

/// What every id of one installation holds: its ClickHouse database and the token.
struct Installation {
    database: String,
    token: String,
}

impl Installation {
    /// The database of `ch`, with the token of the PostgreSQL database of `pg`.
    async fn read(ch: &Client, pg: &tokio_postgres::Client) -> Result<Installation, Error> {
        let database: String = ch
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the database"))?;
        let token: String = pg
            .query_one("SELECT token::text FROM chain_token WHERE id = 1", &[])
            .await
            .map_err(pg_error("read the chain token"))?
            .get(0);
        Ok(Installation { database, token })
    }

    /// `:<token>`, the end of every id.
    fn end(&self) -> String {
        format!(":{}", self.token)
    }

    /// The queries of `system.processes` with an id of this installation that starts with `start`. Only the column
    /// `query_id` is read, the one that `collect` may read; a user without it gets the engine's `ACCESS_DENIED`.
    async fn running(&self, ch: &Client, start: &str) -> Result<u64, Error> {
        ch.query(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, ?) AND endsWith(query_id, ?)",
        )
        .bind(start)
        .bind(self.end())
        .fetch_one()
        .await
        .map_err(ch_error("read the inserts that run"))
    }

    /// `import:<database>:`, the start of every import id.
    fn of_imports(&self) -> String {
        format!("import:{}:", self.database)
    }

    /// The ids of the inserts that run now and can write a body: those of every import run, and those into `events` of
    /// collect.
    async fn of_bodies(&self, ch: &Client) -> Result<BTreeSet<String>, Error> {
        let ids: Vec<String> = ch
            .query(
                "SELECT query_id FROM system.processes \
                 WHERE (startsWith(query_id, ?) OR startsWith(query_id, ?)) AND endsWith(query_id, ?)",
            )
            .bind(self.of_imports())
            .bind(format!("chain:{}:events:", self.database))
            .bind(self.end())
            .fetch_all()
            .await
            .map_err(ch_error("read the inserts of bodies that run"))?;
        Ok(ids.into_iter().collect())
    }

    /// The error `e` of a request with an id, at the step `at`, with the token replaced in the text of the engine: no
    /// error carries it into a log.
    fn error(&self, at: &str, e: clickhouse::error::Error) -> Error {
        match e {
            clickhouse::error::Error::BadResponse(text) if text.contains(&self.token) => {
                ch_error(at)(clickhouse::error::Error::BadResponse(
                    text.replace(&self.token, "<token>"),
                ))
            }
            e => ch_error(at)(e),
        }
    }
}

/// The ids of the statements of a prune that write stored rows again, under the lock `prune`: the copies of `writer::level`
/// and the partitions that `ops::prune` puts in place of others. `prune:<database>:<n>:<token>`. ClickHouse goes on with a
/// statement whose prune has died, and it brings back what a prune after it removed. No `Debug`: the token enters no log
/// (docs/spec/security.md#logs).
pub(crate) struct PruneId(Installation);

/// The copies of this process: the server lists one for a moment after its answer, so each has an id of its own.
static COPIES: AtomicU64 = AtomicU64::new(0);

impl PruneId {
    pub(crate) async fn read(store: &Store) -> Result<PruneId, Error> {
        let ch = store.clickhouse();
        let read = store.postgres_run(Again::Always, |pg| Installation::read(ch, pg));
        Ok(PruneId(read.await?))
    }

    pub(crate) fn next(&self) -> String {
        let n = COPIES.fetch_add(1, Ordering::Relaxed);
        format!("prune:{}:{n}{}", self.0.database, self.0.end())
    }

    /// Whether a copy runs.
    pub(crate) async fn runs(&self, ch: &Client) -> Result<bool, Error> {
        let start = format!("prune:{}:", self.0.database);
        Ok(self.0.running(ch, &start).await? > 0)
    }

    /// The error `e` of a copy, at the step `at`, with no token in it.
    pub(crate) fn error(&self, at: &str, e: clickhouse::error::Error) -> Error {
        self.0.error(at, e)
    }
}

/// The import runs of which an insert runs now.
pub(crate) async fn imports_that_insert(store: &Store) -> Result<BTreeSet<NonZeroU16>, Error> {
    let ch = store.clickhouse();
    let installation = store
        .postgres_run(Again::Always, |pg| Installation::read(ch, pg))
        .await?;
    let (start, ids) = (installation.of_imports(), installation.of_bodies(ch).await?);
    let runs = ids.iter().filter_map(|id| {
        let (run, _) = id.strip_prefix(&start)?.split_once(':')?;
        run.parse().ok()
    });
    Ok(runs.collect())
}

/// Waits until every insert that runs now and can write a body has ended, at most `bound` or `LISTED`; returns how many
/// still run.
pub(crate) async fn bodies_end(store: &Store, bound: Duration) -> Result<usize, Error> {
    let ch = store.clickhouse();
    let installation = store
        .postgres_run(Again::Always, |pg| Installation::read(ch, pg))
        .await?;
    let called = tokio::time::Instant::now();
    let mut left = installation.of_bodies(ch).await?;
    let mut said = false;
    while !left.is_empty() && called.elapsed() < bound.max(LISTED) {
        if called.elapsed() >= LISTED && !said {
            said = true;
            tracing::warn!(
                "the prune waits, at most {} s, for the inserts of events that run now: one can bring rows back that it \
                 has removed",
                bound.as_secs()
            );
        }
        tokio::time::sleep(BODIES_POLL).await;
        let run = installation.of_bodies(ch).await?;
        left.retain(|id| run.contains(id));
    }
    Ok(left.len())
}

/// The ids of the inserts of one import run. No `Debug`: the token enters no log (docs/spec/security.md#logs).
pub(crate) struct ImportIds {
    run: NonZeroU16,
    installation: Installation,
    /// The inserts of this process that have an id: each gets its own, so its parallel streams and its next insert never
    /// meet an id that the server still lists.
    given: AtomicU64,
    /// Before the number: `release:` for maintain, so it and a process that goes on with the run never send one id.
    word: &'static str,
}

impl ImportIds {
    /// The ids of `run` in the database of `ch`, with the token of the PostgreSQL database of `pg`.
    pub(crate) async fn read(
        ch: &Client,
        pg: &tokio_postgres::Client,
        run: NonZeroU16,
    ) -> Result<ImportIds, Error> {
        Ok(ImportIds {
            run,
            installation: Installation::read(ch, pg).await?,
            given: AtomicU64::new(0),
            word: "",
        })
    }

    /// The same ids for maintain, which writes the open blocks of the stopped run again.
    pub(crate) fn of_release(self) -> ImportIds {
        ImportIds {
            word: "release:",
            ..self
        }
    }

    /// The id of the next insert of the run.
    pub(crate) fn next(&self) -> String {
        let n = self.given.fetch_add(1, Ordering::Relaxed);
        format!(
            "{}{}{n}{}",
            self.start(),
            self.word,
            self.installation.end()
        )
    }

    pub(crate) fn writer(&self) -> BodyWriter {
        BodyWriter::Import(self.run)
    }

    /// `import:<database>:<run>:`, the start of every id of the run.
    fn start(&self) -> String {
        format!("import:{}:{}:", self.installation.database, self.run)
    }

    /// The inserts of the run that run now, of this process and of an earlier one.
    pub(crate) async fn running(&self, ch: &Client) -> Result<u64, Error> {
        self.installation.running(ch, &self.start()).await
    }

    /// The error `e` of an insert with an id of the run, at the step `at`, with no token in it.
    pub(crate) fn error(&self, at: &str, e: clickhouse::error::Error) -> Error {
        self.installation.error(at, e)
    }
}

/// The ids of one form of one installation. No `Debug`: the token enters no log (docs/spec/security.md#logs).
pub(crate) struct ChainIds {
    form: Form,
    /// Shared by the forms of one writer: the writer is in the future of its chain, whose size clippy bounds.
    installation: Arc<Installation>,
    /// Per table of the form: every request of this writer with its id was answered, so no query of it with that id
    /// runs. The server still lists an answered query for a moment (#1518), so the next request with that id can get
    /// code 216 from the writer's own ended query (#1834).
    answered: Box<[AtomicBool]>,
}

impl ChainIds {
    /// The ids of `form` of the database of `ch`, with the token of the PostgreSQL database of `pg`.
    pub(crate) async fn read(
        ch: &Client,
        pg: &tokio_postgres::Client,
        form: Form,
    ) -> Result<ChainIds, Error> {
        let installation = Arc::new(Installation::read(ch, pg).await?);
        Ok(ChainIds::new(form, installation))
    }

    fn new(form: Form, installation: Arc<Installation>) -> ChainIds {
        ChainIds {
            form,
            installation,
            answered: form
                .tables()
                .iter()
                .map(|_| AtomicBool::new(false))
                .collect(),
        }
    }

    /// The ids of `form` of the same installation.
    pub(crate) fn of(&self, form: Form) -> ChainIds {
        ChainIds::new(form, Arc::clone(&self.installation))
    }

    /// The id of the inserts into `table`, one of the tables of the form.
    pub(crate) fn id(&self, table: &str) -> String {
        let end = self.installation.end();
        match self.form {
            Form::Collect(lane) => format!("{}{table}:{}{end}", self.start(), lane.as_str()),
            Form::Census => format!("{}{table}{end}", self.start()),
        }
    }

    /// `<word>:<database>:`, the start of every id of the form; one start for both lanes of collect.
    fn start(&self) -> String {
        format!("{}:{}:", self.form.word(), self.installation.database)
    }

    /// A request with the chain id of `table` is sent. Returns whether every earlier request of this writer with that
    /// id was answered; until `answered`, the next call returns false, also when this request fails or is dropped.
    pub(crate) fn sent(&self, table: &str) -> bool {
        self.flag(table)
            .is_some_and(|f| f.swap(false, Ordering::SeqCst))
    }

    /// The request with the chain id of `table` was answered.
    pub(crate) fn answered(&self, table: &str) {
        if let Some(f) = self.flag(table) {
            f.store(true, Ordering::SeqCst);
        }
    }

    /// The flag of `table` in `answered`; none for a table outside the form, whose requests then never count as
    /// answered.
    fn flag(&self, table: &str) -> Option<&AtomicBool> {
        let i = self.form.tables().iter().position(|t| *t == table)?;
        self.answered.get(i)
    }

    /// Whether `e` is code 216: a query with the id runs, of this user or of another one.
    pub(crate) fn held(e: &clickhouse::error::Error) -> bool {
        matches!(e, clickhouse::error::Error::BadResponse(text) if text.contains(HELD))
    }

    /// Waits until the server lists no query with the chain id of `table`, at most `STOP_WAIT_MS`; false at that
    /// bound. It cancels nothing: a query that another writer runs with the id keeps it. Reads only the column
    /// `query_id` of `system.processes`, the one that `collect` may read.
    pub(crate) async fn unlisted(&self, ch: &Client, table: &str) -> Result<bool, Error> {
        let id = self.id(table);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(STOP_WAIT_MS);
        loop {
            let listed: u64 = ch
                .query("SELECT count() FROM system.processes WHERE query_id = ?")
                .bind(&id)
                .fetch_one()
                .await
                .map_err(ch_error("read the chain inserts that run"))?;
            if listed == 0 {
                return Ok(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(UNLISTED_POLL).await;
        }
    }

    /// Sends `SELECT 1` with each id of the form and `replace_running_query = 1`: the engine cancels a running query
    /// of the same user with that id and answers after it ended. Code 216 (the query did not end in 60 s, or a query
    /// of another user holds the id) is `Error::ChainHeld`. The server lists each `SELECT 1` until a moment after its
    /// answer (#1518), so `running` just after can count it; it writes nothing.
    pub(crate) async fn stop(&self, ch: &Client) -> Result<(), Error> {
        for &table in self.form.tables() {
            if let Some(f) = self.flag(table) {
                f.store(false, Ordering::SeqCst);
            }
            ch.query("SELECT 1")
                .with_setting("query_id", self.id(table))
                .with_setting("replace_running_query", "1")
                .with_setting(
                    "replace_running_query_max_wait_ms",
                    STOP_WAIT_MS.to_string(),
                )
                .execute()
                .await
                .map_err(|e| {
                    self.error(table, &format!("stop an earlier insert into {table}"), e)
                })?;
            self.answered(table);
        }
        Ok(())
    }

    /// The queries of `system.processes` with an id of the form of this installation, for collect those of both lanes.
    pub(crate) async fn running(&self, ch: &Client) -> Result<u64, Error> {
        self.installation.running(ch, &self.start()).await
    }

    /// The error `e` of a request with the id of `table`, at the step `at`. Code 216 holds the id, and so the token,
    /// in its text: it becomes `Error::ChainHeld`, which names the table only. Any other engine text gets the token
    /// replaced (`Installation::error`).
    pub(crate) fn error(
        &self,
        table: &'static str,
        at: &str,
        e: clickhouse::error::Error,
    ) -> Error {
        if ChainIds::held(&e) {
            return Error::ChainHeld {
                table,
                form: self.form.word(),
            };
        }
        self.installation.error(at, e)
    }
}
