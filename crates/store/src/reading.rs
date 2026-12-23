//! The ClickHouse client of the read path, whose statements can be counted: serve gives each reader a quota of rows
//! (docs/spec/api.md#access). `RowCount::over` runs a request, and every statement inside it adds the rows that the
//! engine read, so no path of a lookup can leave its rows out.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use clickhouse::error::{Error, Result};
use clickhouse::query::RowCursor;
use clickhouse::sql::Bind;
use clickhouse::{RowOwned, RowRead};
use serde::Serialize;

tokio::task_local! {
    static COUNT: RowCount;
}

/// The rows that ClickHouse read for one request.
#[derive(Clone, Debug, Default)]
pub struct RowCount(Arc<AtomicU64>);

impl RowCount {
    /// Runs `request` and counts its statements. They have to run in its own task: a spawned one is not counted.
    pub async fn over<F: Future>(&self, request: F) -> F::Output {
        COUNT.scope(self.clone(), request).await
    }

    /// The rows of the statements that answered so far.
    pub fn rows(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A client whose statements give rows and nothing else.
#[derive(Clone)]
pub struct Reading(clickhouse::Client);

impl From<clickhouse::Client> for Reading {
    fn from(client: clickhouse::Client) -> Reading {
        Reading(client)
    }
}

impl Reading {
    /// The client for a statement of `reader` with the limits of its request (docs/spec/api.md#budget): the time `left`,
    /// and the `rows` that it may read, none for an estimate, which reads none. It ends with its client, so a request
    /// whose reader went away frees its slot. `reader_public` has all this in its profile, which takes no setting.
    #[must_use]
    pub fn limited(self, left: Duration, rows: Option<u64>) -> Reading {
        // whole seconds, at least 1: 0 is no limit, and the profile of `reader` refuses it
        let seconds = left.as_secs_f64().ceil().max(1.0);
        let client = self
            .0
            .with_setting("max_execution_time", format!("{seconds}"))
            .with_setting("timeout_overflow_mode", "throw")
            .with_setting("cancel_http_readonly_queries_on_client_close", "1");
        Reading(match rows {
            Some(rows) => client
                .with_setting("max_rows_to_read", rows.to_string())
                .with_setting("read_overflow_mode", "throw"),
            None => client,
        })
    }

    pub fn query(&self, sql: &str) -> Read {
        Read(self.0.query(sql))
    }
}

/// One statement, with the methods of `clickhouse::query::Query` that a read uses.
#[must_use]
pub struct Read(clickhouse::query::Query);

impl Read {
    pub fn bind(self, value: impl Bind) -> Read {
        Read(self.0.bind(value))
    }

    pub fn param(self, name: &str, value: impl Serialize) -> Read {
        Read(self.0.param(name, value))
    }

    pub fn with_setting(self, name: &str, value: impl Into<String>) -> Read {
        Read(self.0.with_setting(name, value))
    }

    pub async fn fetch_all<T: RowOwned + RowRead>(self) -> Result<Vec<T>> {
        let mut cursor = self.fetch::<T>()?;
        let mut rows = Vec::new();
        while let Some(row) = cursor.next().await? {
            rows.push(row);
        }
        count(&cursor);
        Ok(rows)
    }

    pub async fn fetch_optional<T: RowOwned + RowRead>(self) -> Result<Option<T>> {
        let mut cursor = self.fetch::<T>()?;
        let row = cursor.next().await?;
        count(&cursor);
        Ok(row)
    }

    pub async fn fetch_one<T: RowOwned + RowRead>(self) -> Result<T> {
        self.fetch_optional().await?.ok_or(Error::RowNotFound)
    }

    fn fetch<T: RowOwned + RowRead>(self) -> Result<RowCursor<T>> {
        let is_counted = COUNT.try_with(|_| ()).is_ok();
        // The head of an answer holds the rows read so far. With this parameter, which is no setting, the answer waits
        // for the end of the statement, and they are all of them.
        let query = if is_counted {
            self.0.with_setting("wait_end_of_query", "1")
        } else {
            self.0
        };
        query.fetch()
    }
}

/// Adds the rows that the answer of `cursor` states to the count of the request, if there is one.
fn count<T>(cursor: &RowCursor<T>) {
    let read = cursor.summary().and_then(|s| s.read_rows());
    let _ = COUNT.try_with(|count| count.0.fetch_add(read.unwrap_or(0), Ordering::Relaxed));
}
