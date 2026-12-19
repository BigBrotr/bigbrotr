//! The chain query ids of collect, `chain:<database>:<table>:<token>` (docs/spec/data.md#writer-stopped): the one code
//! that builds them, stops the inserts that carry one, and counts those that run. The token is the PostgreSQL row
//! `chain_token`, which no ClickHouse user can read, so no other user can hold a chain id and stop collect.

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
const STOP_WAIT_MS: &str = "60000";

/// The ClickHouse error name of code 216: a query with this id runs, of this user or of another one.
const HELD: &str = "(QUERY_WITH_SAME_ID_IS_ALREADY_RUNNING)";

/// The chain ids of one installation. No `Debug`: the token enters no log (docs/spec/security.md#logs).
pub(crate) struct ChainIds {
    /// `chain:<database>:`
    start: String,
    /// `:<token>`
    end: String,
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
        })
    }

    /// The id of the inserts into `table`, one of `TABLES`.
    pub(crate) fn id(&self, table: &str) -> String {
        format!("{}{table}{}", self.start, self.end)
    }

    /// Sends `SELECT 1` with each chain id and `replace_running_query = 1`: the engine cancels a running query of the
    /// same user with that id and answers after it ended. Code 216 (the query did not end in 60 s, or a query of
    /// another user holds the id) is `Error::ChainHeld`. The server lists each `SELECT 1` until a moment after its
    /// answer (#1518), so `running` just after can count it; it writes nothing.
    pub(crate) async fn stop(&self, ch: &clickhouse::Client) -> Result<(), Error> {
        for table in TABLES {
            ch.query("SELECT 1")
                .with_setting("query_id", self.id(table))
                .with_setting("replace_running_query", "1")
                .with_setting("replace_running_query_max_wait_ms", STOP_WAIT_MS)
                .execute()
                .await
                .map_err(|e| {
                    self.error(table, &format!("stop an earlier insert into {table}"), e)
                })?;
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
