//! `Coordination`: the reads of the status rows, from PostgreSQL alone, so `status` works while ClickHouse is down
//! and shows the last state while collect is stopped (docs/spec/flow.md#status, DECISIONS.md "The status rows").

use crate::pg::rows::batch::{self, Batch};
use crate::pg::rows::governor::{self, Governor};
use crate::pg::rows::marked_day::{self, Mark};
use crate::pg::rows::relay_status::{self, Listed, RelayStatus};
use crate::{Engine, Error, pg, pg_error};

/// The writer name of the `batch` rows of collect.
const COLLECT: &str = "collect";

/// One PostgreSQL connection of the coordination database. Each read is one statement.
pub struct Coordination {
    pg: tokio_postgres::Client,
}

impl Coordination {
    /// `postgres_url`: a libpq URL, as for `Store::connect`. No ClickHouse request: the connection is the only I/O.
    pub async fn connect(postgres_url: &str) -> Result<Coordination, Error> {
        let config = postgres_url
            .parse::<tokio_postgres::Config>()
            .map_err(|_| Error::Url {
                engine: Engine::Postgres,
                reason: "not a PostgreSQL URL",
            })?;
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .map_err(pg_error("connect"))?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                tracing::warn!(error = %e, "postgres connection ended");
            }
        });
        Ok(Coordination { pg: client })
    }

    /// The `governor` row, or `None` before the first tick of a governor.
    pub async fn governor(&self) -> Result<Option<Governor>, Error> {
        governor::read(&self.pg).await
    }

    /// Every `relay_status` row with the URL of its relay, in relay order, from one snapshot.
    pub async fn relay_statuses(&self) -> Result<Vec<Listed>, Error> {
        relay_status::list(&self.pg).await
    }

    /// The row of the relay whose stored URL is `url`; `None` for a URL of no relay, or a relay with no row yet.
    pub async fn relay_status(&self, url: &str) -> Result<Option<RelayStatus>, Error> {
        relay_status::read_url(&self.pg, url).await
    }

    /// The newest `n` `batch` rows of collect, the highest epoch first.
    pub async fn epochs(&self, n: u32) -> Result<Vec<Batch>, Error> {
        batch::newest(&self.pg, COLLECT, n).await
    }

    /// W, in Unix milliseconds: the highest `w` of collect, as `Store::w_ms` reads it; `None` before its first epoch.
    pub async fn w_ms(&self) -> Result<Option<i64>, Error> {
        pg::w_ms(&self.pg).await.map_err(pg_error("read W"))
    }

    /// The insert days marked for a locator rebuild, by table and day.
    pub async fn marked_days(&self) -> Result<Vec<Mark>, Error> {
        marked_day::list(&self.pg).await
    }
}
