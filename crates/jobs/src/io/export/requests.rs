//! The requests to delete and to vanish that the marks of a folder rest on and that its filter leaves out
//! (docs/spec/data.md#export): each file of `events` adds those that name its rows to a table of one session of the
//! engine, on its disk, so no memory follows from the size of the record.

use std::convert::Infallible;
use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use clickhouse::query::Query;
use clickhouse::{RowOwned, RowRead};
use tokio::sync::Mutex;

use super::rows::{Rows, Select, Source};
use crate::Error;
use crate::io::folder::Form;
use crate::stats::run::{self, Job, Params};

/// The engine forgets a session after this time with no statement, the longest that it takes. A wait for the go-ahead
/// has no bound, so the session gets a statement in each `ALIVE`.
const FORGOTTEN_S: &str = "3600";
const ALIVE: Duration = Duration::from_secs(600);

/// A session of the engine, whose temporary tables only its own statements see. It takes one statement at a time.
#[derive(Debug)]
pub(super) struct Session {
    id: String,
    one: Mutex<()>,
}

impl Session {
    pub(super) fn new() -> Session {
        let n = RandomState::new().hash_one("export");
        Session {
            id: format!("export.requests.{n:016x}"),
            one: Mutex::new(()),
        }
    }

    /// `query` as a statement of the session; the caller holds `one`.
    pub(super) fn of(&self, query: Query) -> Query {
        query
            .with_setting("session_id", &self.id)
            .with_setting("session_timeout", FORGOTTEN_S)
    }

    pub(super) async fn alone(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.one.lock().await
    }

    pub(super) async fn rows<T: RowOwned + RowRead>(
        &self,
        job: Job<'_>,
        sql: &str,
        params: Params<'_>,
        kind: &str,
    ) -> Result<Vec<T>, Error> {
        let _turn = run::may_start(job).await;
        let query = self.of(run::open(job.store, sql, params, kind)?);
        let _alone = self.alone().await;
        query.fetch_all().await.map_err(run::failed(kind))
    }

    async fn execute(&self, job: Job<'_>, sql: &str, params: Params<'_>) -> Result<(), Error> {
        const KIND: &str = "export.requests.named";
        let _turn = run::may_start(job).await;
        let query = self.of(run::open(job.store, sql, params, KIND)?);
        let _alone = self.alone().await;
        query.execute().await.map_err(run::failed(KIND))
    }

    /// Keeps the session known to the engine while the work beside it waits; it never ends.
    pub(super) async fn keep(&self, job: Job<'_>) -> Infallible {
        loop {
            tokio::time::sleep(ALIVE).await;
            let _alone = self.alone().await;
            if let Ok(query) = run::open(job.store, "SELECT 1", &[], "export.requests.keep") {
                // A session that is gone fails the next statement of the work, which says it.
                _ = self.of(query).execute().await;
            }
        }
    }

    /// Makes the table that the files of `events` fill.
    pub(super) async fn begin(&self, job: Job<'_>) -> Result<(), Error> {
        let sql = "CREATE TEMPORARY TABLE named (k1 UInt16, k2 FixedString(32), k3 UInt64, k4 FixedString(32), \
                   weight UInt64, level String, inside Bool) ENGINE = MergeTree ORDER BY (k1, k2, k3, k4)";
        self.execute(job, sql, &[]).await
    }

    /// Adds the requests that name a row of `file`, a file of `events` with the rows of `select`.
    pub(super) async fn add(
        &self,
        job: Job<'_>,
        events: &Source,
        select: &Select,
        form: Form,
        file: &Rows,
    ) -> Result<(), Error> {
        let (sql, params) = events.naming(select, form, file);
        self.execute(job, &sql, &params).await
    }

    /// Makes `request` once every file has added its own: each request once, and none that is a row of `events`. The
    /// rows of `named` come in the order of the key, so no group waits for another one.
    pub(super) async fn end(&self, job: Job<'_>) -> Result<(), Error> {
        let sql = "CREATE TEMPORARY TABLE request ENGINE = MergeTree ORDER BY (k1, k2, k3, k4) AS \
                   SELECT k1, k2, k3, k4, max(weight) AS weight, max(level) AS level FROM named \
                   GROUP BY k1, k2, k3, k4 HAVING NOT max(inside) SETTINGS optimize_aggregation_in_order = 1";
        self.execute(job, sql, &[]).await
    }
}

/// The rows of `request` as the cut into files reads them.
pub(super) const CUT: &str =
    "SELECT k1, k2, k3, k4, weight, toUInt16(0) AS src, k3 AS created_at, level FROM request";

/// Whether the folder of `select` can lack a request that names one of its events. One of every event has them all.
pub(super) fn can_lack(select: &Select) -> bool {
    !(select.kinds.is_empty()
        && (select.from, select.to) == (0, u64::MAX)
        && select.relay == 0
        && select.first_ins == 0)
}
