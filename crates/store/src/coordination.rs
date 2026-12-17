//! `Coordination`: the reads of the status rows, from PostgreSQL alone, so `status` works while ClickHouse is down
//! and shows the last state while collect is stopped (docs/spec/flow.md#status, DECISIONS.md "The status rows").
//!
//! A read of more than one statement runs in one REPEATABLE READ READ ONLY transaction: its rows come from one
//! committed state, and it writes nothing. A read cancelled in flight leaves no transaction open: `tokio-postgres`
//! sends `ROLLBACK` when the unfinished transaction drops.

use bigbrotr_core::url::RelayUrl;
use tokio_postgres::{IsolationLevel, Transaction};

use crate::pg::rows::batch::{self, Batch};
use crate::pg::rows::governor::{self, Governor};
use crate::pg::rows::marked_day::{self, Mark};
use crate::pg::rows::relay_status::{self, Listed, RelayStatus};
use crate::{Error, pg, pg_error};

/// The writer name of the `batch` rows of collect.
const COLLECT: &str = "collect";

/// One PostgreSQL connection of the coordination database.
pub struct Coordination {
    pg: tokio_postgres::Client,
}

/// The rows of `status` from one committed state.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The `governor` row, or `None` before the first tick of a governor.
    pub governor: Option<Governor>,
    /// The newest `batch` rows of collect, the highest epoch first.
    pub epochs: Vec<Batch>,
    /// The insert days marked for a locator rebuild, by table and day.
    pub marked_days: Vec<Mark>,
}

/// The answer for one relay URL. "Not found" and "cannot answer" are different exits (docs/spec/cli.md#exit-codes).
#[derive(Clone, Debug, PartialEq)]
pub enum RelayLookup {
    /// No `relay` row has the URL.
    NoRelay,
    /// A relay with no `relay_status` row: collect has not written one for it yet.
    NoRow,
    Row(Box<RelayStatus>),
}

impl Coordination {
    /// `postgres_url`: a libpq URL, as for `Store::connect`. No ClickHouse request: the connection is the only I/O.
    pub async fn connect(postgres_url: &str) -> Result<Coordination, Error> {
        let config = crate::postgres_config(postgres_url)?;
        Ok(Coordination {
            pg: crate::postgres_client(&config).await?,
        })
    }

    /// The governor row, the newest `n` epochs of collect and the marked days, from one snapshot: a tick that commits
    /// while the read runs is in all three or in none.
    pub async fn snapshot(&mut self, n: u32) -> Result<Snapshot, Error> {
        let tx = self.read_only().await?;
        let snapshot = Snapshot {
            governor: governor::read(&tx).await?,
            epochs: batch::newest(&tx, COLLECT, n).await?,
            marked_days: marked_day::list(&tx).await?,
        };
        end(tx).await?;
        Ok(snapshot)
    }

    /// Every `relay_status` row with the URL of its relay, in relay order, from one snapshot.
    pub async fn relay_statuses(&self) -> Result<Vec<Listed>, Error> {
        relay_status::list(&self.pg).await
    }

    /// The status of the relay whose stored URL is `url`. `RelayUrl` is the canonical form that the `relay` table
    /// stores, so two spellings of one URL find one relay.
    pub async fn relay(&mut self, url: &RelayUrl) -> Result<RelayLookup, Error> {
        let tx = self.read_only().await?;
        let at = "read the relay of a URL";
        let row = tx
            .query_opt("SELECT id FROM relay WHERE url = $1", &[&url.as_str()])
            .await
            .map_err(pg_error(at))?;
        let id: Option<i32> = row
            .map(|r| r.try_get(0))
            .transpose()
            .map_err(pg_error(at))?;
        let lookup = match id {
            None => RelayLookup::NoRelay,
            Some(id) => match relay_status::read(&tx, id).await? {
                None => RelayLookup::NoRow,
                Some(row) => RelayLookup::Row(Box::new(row)),
            },
        };
        end(tx).await?;
        Ok(lookup)
    }

    /// W, in Unix milliseconds: the highest `w` of collect, as `Store::w_ms` reads it; `None` before its first epoch.
    pub async fn w_ms(&self) -> Result<Option<i64>, Error> {
        pg::w_ms(&self.pg).await.map_err(pg_error("read W"))
    }

    /// The highest `version` of the PostgreSQL ledger `schema_migrations` (docs/spec/data.md#migrations); `None` with
    /// no row.
    pub async fn postgres_schema(&self) -> Result<Option<i32>, Error> {
        self.pg
            .query_one("SELECT max(version) FROM schema_migrations", &[])
            .await
            .and_then(|r| r.try_get(0))
            .map_err(pg_error("read the PostgreSQL schema version"))
    }

    async fn read_only(&mut self) -> Result<Transaction<'_>, Error> {
        self.pg
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(pg_error("start a read-only transaction"))
    }
}

/// Ends a read-only transaction. It wrote nothing, so `COMMIT` only frees its snapshot.
async fn end(tx: Transaction<'_>) -> Result<(), Error> {
    tx.commit()
        .await
        .map_err(pg_error("end a read-only transaction"))
}
