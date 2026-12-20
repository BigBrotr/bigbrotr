//! The chain query ids of collect, `chain:<database>:<table>:<token>` (docs/spec/data.md#writer-stopped): the one code
//! that builds them, stops the inserts that carry one, and counts those that run. The token is the PostgreSQL row
//! `chain_token`, which no ClickHouse user can read, so no other user can hold a chain id and stop collect.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{Error, ch_error, pg_error};

/// The tables of the inserts that the chain of collect waits for with no deadline: the inserts with a chain id.
const TABLES: [&str; 7] = [
    "relays",
    "hosts",
    "events",
    "sightings",
    "checks",
    "sessions",
    "samples",
];

/// How long the engine may take to stop a query that holds a chain id: above the longest measured `events` step (33 s).
const STOP_WAIT_MS: u64 = 60_000;

/// The pause between two reads of `unlisted`: the server drops an answered query from its list within milliseconds
/// (listed 9 ms after its start under load, #1518).
const UNLISTED_POLL: std::time::Duration = std::time::Duration::from_millis(2);

/// The ClickHouse error name of code 216: a query with this id runs, of this user or of another one.
const HELD: &str = "(QUERY_WITH_SAME_ID_IS_ALREADY_RUNNING)";

/// The chain ids of one installation. No `Debug`: the token enters no log (docs/spec/security.md#logs).
pub(crate) struct ChainIds {
    /// `chain:<database>:`
    start: String,
    /// `:<token>`
    end: String,
    /// Per table of `TABLES`: every request of this writer with its id was answered, so no query of it with that id
    /// runs. The server still lists an answered query for a moment (#1518), so the next request with that id can get
    /// code 216 from the writer's own ended query (#1834).
    answered: [AtomicBool; TABLES.len()],
}

impl ChainIds {
    /// The ids of the database of `ch`, with the token of the PostgreSQL database of `pg`.
    pub(crate) async fn read(
        ch: &clickhouse::Client,
        pg: &tokio_postgres::Client,
    ) -> Result<ChainIds, Error> {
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
        Ok(ChainIds {
            start: format!("chain:{database}:"),
            end: format!(":{token}"),
            answered: std::array::from_fn(|_| AtomicBool::new(false)),
        })
    }

    /// The id of the inserts into `table`, one of `TABLES`.
    pub(crate) fn id(&self, table: &str) -> String {
        format!("{}{table}{}", self.start, self.end)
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

    /// The flag of `table` in `answered`; none for a table outside `TABLES`, whose requests then never count as
    /// answered.
    fn flag(&self, table: &str) -> Option<&AtomicBool> {
        let i = TABLES.iter().position(|t| *t == table)?;
        self.answered.get(i)
    }

    /// Whether `e` is code 216: a query with the id runs, of this user or of another one.
    pub(crate) fn held(e: &clickhouse::error::Error) -> bool {
        matches!(e, clickhouse::error::Error::BadResponse(text) if text.contains(HELD))
    }

    /// Waits until the server lists no query with the chain id of `table`, at most `STOP_WAIT_MS`; false at that
    /// bound. It cancels nothing: a query that another writer runs with the id keeps it. Reads only the column
    /// `query_id` of `system.processes`, the one that `collect` may read.
    pub(crate) async fn unlisted(
        &self,
        ch: &clickhouse::Client,
        table: &str,
    ) -> Result<bool, Error> {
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

    /// Sends `SELECT 1` with each chain id and `replace_running_query = 1`: the engine cancels a running query of the
    /// same user with that id and answers after it ended. Code 216 (the query did not end in 60 s, or a query of
    /// another user holds the id) is `Error::ChainHeld`. The server lists each `SELECT 1` until a moment after its
    /// answer (#1518), so `running` just after can count it; it writes nothing.
    pub(crate) async fn stop(&self, ch: &clickhouse::Client) -> Result<(), Error> {
        for table in TABLES {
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

    /// The queries of `system.processes` with a chain id of this installation. Only the column `query_id` is read,
    /// the one that `collect` may read; a user without it gets the engine's `ACCESS_DENIED`.
    pub(crate) async fn running(&self, ch: &clickhouse::Client) -> Result<u64, Error> {
        ch.query(
            "SELECT count() FROM system.processes WHERE startsWith(query_id, ?) AND endsWith(query_id, ?)",
        )
        .bind(&self.start)
        .bind(&self.end)
        .fetch_one()
        .await
        .map_err(ch_error("read the chain inserts that run"))
    }

    /// The error `e` of a request with the chain id of `table`, at the step `at`. Code 216 holds the id, and so the
    /// token, in its text: it becomes `Error::ChainHeld`, which names the table only. Any other engine text that holds
    /// the token gets it replaced, so no error of a chain request carries it into a log.
    pub(crate) fn error(
        &self,
        table: &'static str,
        at: &str,
        e: clickhouse::error::Error,
    ) -> Error {
        let token = &self.end[1..];
        match e {
            clickhouse::error::Error::BadResponse(text) if text.contains(HELD) => {
                Error::ChainHeld { table }
            }
            clickhouse::error::Error::BadResponse(text) if text.contains(token) => ch_error(at)(
                clickhouse::error::Error::BadResponse(text.replace(token, "<token>")),
            ),
            e => ch_error(at)(e),
        }
    }
}
