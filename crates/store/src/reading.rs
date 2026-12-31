//! The ClickHouse client of the read path, whose statements can be counted: serve gives each reader a quota of rows
//! (docs/spec/api.md#access), and an answer says what it cost. `RowCount::over` runs a request, and every statement
//! inside it adds the rows that the engine read, so no path of a lookup can leave its rows out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clickhouse::error::{Error, Result};
use clickhouse::sql::Bind;
use clickhouse::{RowOwned, RowRead};
use serde::Serialize;

use crate::client::{Client, Query, RowStream};

tokio::task_local! {
    static COUNT: RowCount;
    /// Whether a statement runs in the slot of the request (`in_a_slot`).
    static BUSY: Arc<AtomicBool>;
}

/// Runs `reads` in a slot of the reader. ClickHouse takes as many statements of a user as `serve` has slots for it, and
/// refuses one more, so the reads of one slot run one statement at a time: two of them at once are a fault of the code,
/// which a debug build stops at.
pub async fn in_a_slot<F: Future>(reads: F) -> F::Output {
    BUSY.scope(Arc::default(), reads).await
}

/// `in_a_slot`, or in the slot that the caller has.
async fn in_this_slot<F: Future>(reads: F) -> F::Output {
    match BUSY.try_with(Arc::clone) {
        Ok(slot) => BUSY.scope(slot, reads).await,
        Err(_) => in_a_slot(reads).await,
    }
}

/// The rows of a statement with no answer, for each microsecond that it ran (start value): 20 M a second, the rate of
/// the operator budget (docs/spec/api.md#budget).
const UNANSWERED_ROWS_PER_US: u64 = 20;

/// The rows that ClickHouse read for one request.
#[derive(Clone, Debug)]
pub struct RowCount {
    rows: Arc<AtomicU64>,
    /// The rows that one statement may read.
    most: u64,
}

impl RowCount {
    /// Of a request whose statements read at most `most` rows each.
    pub fn new(most: u64) -> RowCount {
        RowCount {
            rows: Arc::default(),
            most,
        }
    }

    /// Runs `request` in one slot and counts its statements. They have to run in its own task: a spawned one is not
    /// counted.
    pub async fn over<F: Future>(&self, request: F) -> F::Output {
        in_this_slot(COUNT.scope(self.clone(), request)).await
    }

    /// Runs `read`, which is all or a part of a request, and gives its rows and its time beside it. Each statement of it
    /// reads at most `most` rows.
    pub async fn measured<F: Future>(most: u64, read: F) -> (F::Output, u64, Duration) {
        let start = Instant::now();
        let (out, rows) = match COUNT.try_with(Clone::clone) {
            Ok(count) => {
                let before = count.rows();
                (read.await, count.rows().saturating_sub(before))
            }
            Err(_) => {
                let count = RowCount::new(most);
                (count.over(read).await, count.rows())
            }
        };
        let took = start.elapsed();
        tracing::info!(rows, ms = took.as_millis(), "an answer is read");
        (out, rows, took)
    }

    /// Counts `rows` of a work that is no statement and goes over that many records in memory.
    pub fn add(&self, rows: u64) {
        self.rows.fetch_add(rows, Ordering::Relaxed);
    }

    /// The same for the request of this task, if it is one: rows that it read from PostgreSQL.
    pub fn add_here(rows: u64) {
        let _ = COUNT.try_with(|count| count.add(rows));
    }

    /// The rows of the statements that ended so far.
    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Relaxed)
    }
}

/// A statement on its way. Only an answer states its rows. A statement that ends with none, at a limit or with its
/// client, read rows too, so it counts by its time: else a client that goes away before each answer passes its quota.
struct Sent {
    sql: String,
    count: Option<RowCount>,
    slot: Option<Arc<AtomicBool>>,
    at: Instant,
    answered: Option<u64>,
}

impl Sent {
    fn now(sql: String) -> Sent {
        let slot = BUSY.try_with(Arc::clone).ok();
        let is_busy = slot
            .as_ref()
            .is_some_and(|s| s.swap(true, Ordering::Relaxed));
        debug_assert!(
            !is_busy,
            "a second statement at one time in one slot: {sql}"
        );
        Sent {
            sql,
            count: COUNT.try_with(Clone::clone).ok(),
            slot,
            at: Instant::now(),
            answered: None,
        }
    }

    fn answered<T>(&mut self, cursor: &RowStream<T>) -> u64 {
        let read = cursor.summary().and_then(|s| s.read_rows());
        *self.answered.insert(read.unwrap_or(0))
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        if let Some(slot) = &self.slot {
            slot.store(false, Ordering::Relaxed);
        }
        let ms = self.at.elapsed().as_millis();
        tracing::debug!(rows = self.answered, ms, "{}", self.sql);
        let Some(count) = &self.count else { return };
        let rows = self.answered.unwrap_or_else(|| {
            let ran = u64::try_from(self.at.elapsed().as_micros()).unwrap_or(u64::MAX);
            ran.saturating_mul(UNANSWERED_ROWS_PER_US).min(count.most)
        });
        count.rows.fetch_add(rows, Ordering::Relaxed);
    }
}

/// A client whose statements give rows and nothing else.
#[derive(Clone)]
pub struct Reading(Client);

impl From<Client> for Reading {
    fn from(client: Client) -> Reading {
        Reading(client)
    }
}

impl Reading {
    /// The client for a statement of a request with the time `left`, and no setting: one that ClickHouse refuses waits as
    /// long as the request may, then the request ends as busy.
    #[must_use]
    pub fn within(self, left: Duration) -> Reading {
        Reading(self.0.for_reads(left))
    }

    /// The client for a statement of `reader` with the limits of its request (docs/spec/api.md#budget): the time `left`,
    /// and the `rows` that it may read, none for an estimate, which reads none. It takes at most 4 threads, where the SQL
    /// of the owner may take half of the cores: many requests run side by side. It ends with its client, so a request whose
    /// reader went away frees its slot. A statement that ClickHouse refuses waits as long as the request may, then the
    /// request ends as busy. `reader_public` has the limits in its profile, which takes no setting (`within`).
    #[must_use]
    pub fn limited(self, left: Duration, rows: Option<u64>) -> Reading {
        // whole seconds, at least 1: 0 is no limit, and the profile of `reader` refuses it
        let seconds = left.as_secs_f64().ceil().max(1.0);
        let client = self
            .within(left)
            .0
            .with_setting("max_execution_time", format!("{seconds}"))
            .with_setting("timeout_overflow_mode", "throw")
            .with_setting("max_threads", "4")
            .with_setting("cancel_http_readonly_queries_on_client_close", "1");
        Reading(match rows {
            Some(rows) => client
                .with_setting("max_rows_to_read", rows.to_string())
                .with_setting("read_overflow_mode", "throw"),
            None => client,
        })
    }

    pub fn query(&self, sql: &str) -> Read {
        Read {
            query: self.0.query(sql),
            sql: sql.to_owned(),
        }
    }
}

/// The rows of one statement of a request, one after the other. It has the slot of the request until it drops.
pub struct Flow<T> {
    rows: RowStream<T>,
    _sent: Sent,
}

impl<T: RowOwned + RowRead> Flow<T> {
    /// The next row; `None` after the last.
    pub async fn next(&mut self) -> Result<Option<T>> {
        self.rows.next().await
    }
}

/// The head of an answer holds the rows read so far. With this parameter, which is no setting, the answer waits for the
/// end of the statement, and they are all of them.
const WHOLE: (&str, &str) = ("wait_end_of_query", "1");

/// One statement, with the methods of `Query` that a read uses.
#[must_use]
pub struct Read {
    query: Query,
    /// Its text, with the names of its parameters and no value.
    sql: String,
}

impl Read {
    fn with(self, change: impl FnOnce(Query) -> Query) -> Read {
        Read {
            query: change(self.query),
            sql: self.sql,
        }
    }

    pub fn bind(self, value: impl Bind) -> Read {
        self.with(|q| q.bind(value))
    }

    pub fn param(self, name: &str, value: impl Serialize) -> Read {
        self.with(|q| q.param(name, value))
    }

    pub fn with_setting(self, name: &str, value: impl Into<String>) -> Read {
        self.with(|q| q.with_setting(name, value))
    }

    /// The rows one after the other, for an answer that no memory holds whole. It is no read of a request: a count of a
    /// request (`RowCount::over`) does not see its rows.
    pub fn stream<T>(self) -> RowStream<T> {
        self.query.fetch()
    }

    /// `stream` for a request. The engine says what it read only behind the last row, so it counts by its time.
    pub fn flow<T>(self) -> Flow<T> {
        Flow {
            _sent: Sent::now(self.sql.clone()),
            rows: self.stream(),
        }
    }

    pub async fn fetch_all<T: RowOwned + RowRead>(self) -> Result<Vec<T>> {
        Ok(self.rows().await?.0)
    }

    /// `fetch_all`, and the rows that the engine read for it.
    pub async fn fetch_counted<T: RowOwned + RowRead>(self) -> Result<(Vec<T>, u64)> {
        self.with_setting(WHOLE.0, WHOLE.1).rows().await
    }

    async fn rows<T: RowOwned + RowRead>(self) -> Result<(Vec<T>, u64)> {
        let mut sent = Sent::now(self.sql.clone());
        let mut cursor = self.fetch::<T>(&sent);
        let mut rows = Vec::new();
        while let Some(row) = cursor.next().await? {
            rows.push(row);
        }
        Ok((rows, sent.answered(&cursor)))
    }

    pub async fn fetch_optional<T: RowOwned + RowRead>(self) -> Result<Option<T>> {
        let mut sent = Sent::now(self.sql.clone());
        let mut cursor = self.fetch::<T>(&sent);
        let row = cursor.next().await?;
        sent.answered(&cursor);
        Ok(row)
    }

    pub async fn fetch_one<T: RowOwned + RowRead>(self) -> Result<T> {
        self.fetch_optional().await?.ok_or(Error::RowNotFound)
    }

    /// Gives `take` one row after the other, until it wants no more.
    pub async fn fetch_each<T: RowOwned + RowRead>(
        self,
        mut take: impl FnMut(T) -> bool,
    ) -> Result<()> {
        let mut sent = Sent::now(self.sql.clone());
        let mut cursor = self.fetch::<T>(&sent);
        while let Some(row) = cursor.next().await? {
            if !take(row) {
                break;
            }
        }
        sent.answered(&cursor);
        Ok(())
    }

    fn fetch<T>(self, sent: &Sent) -> RowStream<T> {
        let query = if sent.count.is_some() {
            self.query.with_setting(WHOLE.0, WHOLE.1)
        } else {
            self.query
        };
        query.fetch()
    }
}
