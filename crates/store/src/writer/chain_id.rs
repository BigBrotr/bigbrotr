//! The query ids of the writers of the record: `chain:<database>:<table>:<lane>:<token>` of collect,
//! `census:<database>:<table>:<token>`, `import:<database>:<run>:<n>:<token>`, and with the start of its writer what one
//! writes again (`Rewriter`). The one code that builds them, stops the inserts that carry one, and counts those that run. The
//! token is the PostgreSQL row `chain_token`, which no ClickHouse user can read, so no other user can stop a writer.

use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::Lane;
use crate::client::{Client, Query};
use crate::{Error, ch_error, pg_error};

/// The writer whose inserts carry the ids, and so the first word of each id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// The chain of one lane of collect: every insert that it sends. Both lanes write a table at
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
                "relay_urls",
                "hosts",
                "by_arrival",
                "tray_copy_changes",
                "tray_events",
                "events",
                "copy_changes",
                "ids",
                "checks",
                "relay_checks",
                "relay_facts",
                "tray_readings",
                "readings",
            ],
            Form::Census => &[
                "hosts",
                "relay_urls",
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

/// The ClickHouse error name of code 216: a query with this id runs, of this user or of another one.
const HELD: &str = "(QUERY_WITH_SAME_ID_IS_ALREADY_RUNNING)";

/// What every id of one installation holds: its ClickHouse database and the token. No `Debug`: the token enters no log
/// (docs/spec/security.md#logs).
pub(super) struct Installation {
    pub(super) database: String,
    token: String,
}

impl Installation {
    /// The database of `ch`, with the token of the PostgreSQL database of `pg`.
    pub(super) async fn read(
        ch: &Client,
        pg: &tokio_postgres::Client,
    ) -> Result<Installation, Error> {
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
    pub(super) fn end(&self) -> String {
        format!(":{}", self.token)
    }

    /// The queries of `system.processes` with an id of this installation that starts with `start`. Only the column
    /// `query_id` is read, the one that `collect` may read; a user without it gets the engine's `ACCESS_DENIED`.
    pub(super) async fn running(&self, ch: &Client, start: &str) -> Result<u64, Error> {
        ch.query(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, ?) AND endsWith(query_id, ?)",
        )
        .bind(start)
        .bind(self.end())
        .fetch_one()
        .await
        .map_err(ch_error("read the inserts that run"))
    }

    /// The error `e` of a request with an id, at the step `at`, with the token replaced in the text of the engine: no
    /// error carries it into a log.
    pub(super) fn error(&self, at: &str, e: clickhouse::error::Error) -> Error {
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

/// What a writer writes again of rows that are stored, or in the tray. A removal waits for a writer that runs, and these
/// inserts are of it: the server goes on with one after its client died.
pub(crate) struct Rewriter {
    ch: Client,
    installation: Arc<Installation>,
    /// Of no other process: an insert of one that died can still run.
    start: String,
    sent: AtomicU64,
}

impl Rewriter {
    fn of(ch: &Client, installation: &Arc<Installation>, writer: &str) -> Rewriter {
        Rewriter {
            ch: ch.clone(),
            installation: Arc::clone(installation),
            start: format!("{writer}rewrite-{:016x}:", RandomState::new().hash_one(0)),
            sent: AtomicU64::new(0),
        }
    }

    pub(crate) fn ch(&self) -> &Client {
        &self.ch
    }

    /// Sends `query` under an id of the writer. An error is one of the step `at`.
    pub(crate) async fn send(&self, at: &str, query: Query) -> Result<(), Error> {
        let n = self.sent.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}{n}{}", self.start, self.installation.end());
        let sent = query.with_setting("query_id", id).execute().await;
        sent.map_err(|e| self.installation.error(at, e))
    }
}

/// The ids of the inserts of one import run. No `Debug`: the token enters no log (docs/spec/security.md#logs).
pub(crate) struct ImportIds {
    run: NonZeroU16,
    installation: Arc<Installation>,
    /// The inserts of this process that have an id: each gets its own, so its parallel streams and its next insert never
    /// meet an id that the server still lists.
    given: AtomicU64,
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
            installation: Arc::new(Installation::read(ch, pg).await?),
            given: AtomicU64::new(0),
        })
    }

    pub(crate) fn run(&self) -> NonZeroU16 {
        self.run
    }

    pub(crate) fn rewriter(&self, ch: &Client) -> Rewriter {
        Rewriter::of(ch, &self.installation, &self.start())
    }

    /// The id of the next insert of the run.
    pub(crate) fn next(&self) -> String {
        let n = self.given.fetch_add(1, Ordering::Relaxed);
        format!("{}{n}{}", self.start(), self.installation.end())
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

    pub(crate) fn rewriter(&self, ch: &Client) -> Rewriter {
        Rewriter::of(ch, &self.installation, &self.start())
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
