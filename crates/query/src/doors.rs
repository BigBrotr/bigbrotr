//! How the core reads the store: the limits of a request on each statement, and a refusal as an error of the core.

use std::time::{Duration, Instant};

use bigbrotr_core::clock;
use bigbrotr_core::doc::{MissingWord, Sought};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::lookup::{self, Door, Limit, Limits, Log, LookupError};

use crate::{Budget, Query, ReadError, TooBroad, from_lookup};

/// The tables that the job of an insert day fills.
pub(crate) const DAILY: [&str; 6] = [
    "author_counts",
    "author_kind",
    "current",
    "deletion",
    "list_span",
    "write_relay_span",
];

/// What a client changes in every lookup that does not fit its budget.
pub(crate) const USE_SQL: &str = "use SQL for scans";

/// The limits of SQL, those of the profile `bb_reader`: no row limit, and its `max_execution_time`.
pub(crate) const SQL: Budget = Budget {
    max_rows_to_read: u64::MAX,
    max_time: Duration::from_secs(600),
};

impl Query {
    /// The collected relays whose URL is no secret (docs/spec/census.md#url-rules, R11), by URL.
    pub async fn collected_relays(&self) -> Result<Vec<RelayUrl>, ReadError> {
        let all = lookup::registered(&self.store, &self.collect, clock::now_ms(), Log::LeftOut);
        let all = all.await?;
        let collected = all.iter().filter(|relay| relay.is_collected(&self.collect));
        let mut urls: Vec<RelayUrl> = collected
            .filter_map(|relay| canonical(&relay.url).ok())
            .filter(|url| !url.secret_path())
            .collect();
        urls.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(urls)
    }

    /// The rows of `sql`, the read of `what`, inside `rest`; with no time left it is not sent.
    pub(crate) async fn read<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        what: &str,
        rest: Rest,
    ) -> Result<Vec<T>, LookupError> {
        self.read_with(sql, &[], what, rest).await
    }

    /// `read` of a statement with parameters, each its name and its value as text.
    pub(crate) async fn read_with<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        params: &[(&str, &str)],
        what: &str,
        rest: Rest,
    ) -> Result<Vec<T>, LookupError> {
        let left = rest.ends.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(late(what));
        }
        let log = format!("query {what}");
        let query = self.statement(sql, left, Some(rest.budget.max_rows_to_read), log);
        params
            .iter()
            .fold(query, |query, (name, value)| query.param(name, value))
            .fetch_all()
            .await
            .map_err(|source| unread(what, source))
    }

    /// The last insert day that the statistics job has ended for each of `tables`, or the first of them that has none.
    pub(crate) async fn last_day(
        &self,
        tables: &[&'static str],
        rest: Rest,
    ) -> Result<Result<u16, &'static str>, LookupError> {
        let done = self.last_days(tables, rest).await?;
        let day = |table: &&'static str| {
            let of = done.iter().find(|(name, _)| name == table);
            of.map(|(_, day)| *day).ok_or(*table)
        };
        Ok(tables
            .iter()
            .map(day)
            .try_fold(u16::MAX, |last, day| Ok(last.min(day?))))
    }

    /// Each of `tables` that has an insert day whose statistics job has ended, with the last one.
    pub(crate) async fn last_days(
        &self,
        tables: &[&'static str],
        rest: Rest,
    ) -> Result<Vec<(String, u16)>, LookupError> {
        let sql = format!(
            "SELECT toString(tbl), done_insert_day FROM bigbrotr.derived_state FINAL WHERE tbl IN ('{}')",
            tables.join("', '")
        );
        let mut done: Vec<(String, u16)> = self.read(&sql, "last day of the tables", rest).await?;
        done.retain(|(_, day)| *day > 0);
        Ok(done)
    }

    /// The registry number and the URL of the canonical relay of `url`, any address of it; `NoRelay` for one that the
    /// registry does not hold (`Door::finds`).
    pub(crate) async fn canonical(
        &self,
        url: &RelayUrl,
        rest: Rest,
    ) -> Result<(u32, String), LookupError> {
        self.door(rest).finds(url)?;
        let sql = "SELECT id, argMax(url, discovered_at) FROM bigbrotr.relay_urls WHERE id IN (\
                   SELECT dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) FROM bigbrotr.relay_urls \
                   WHERE url = {relay:String}) GROUP BY id";
        let params = [("relay", url.as_str())];
        let found = self
            .read_with(sql, &params, "canonical relay", rest)
            .await?;
        found.into_iter().next().ok_or(LookupError::NoRelay)
    }

    /// The store of a lookup inside `rest`.
    pub(crate) fn door(&self, rest: Rest) -> Door<'_> {
        let rows = rest.budget.max_rows_to_read;
        let door = Door::limited(
            &self.store,
            Limits {
                max_rows_to_read: (!self.limits_in_profile).then_some(rows),
                max_time: rest.ends.saturating_duration_since(Instant::now()),
            },
        );
        if self.hides_paths {
            door.hiding_paths()
        } else {
            door
        }
    }
}

/// What is left of one request: each of its statements may read the rows of the budget, all of them together take its
/// time.
#[derive(Clone, Copy, Debug)]
pub struct Rest {
    pub(crate) budget: Budget,
    ends: Instant,
}

impl Rest {
    /// The time of `budget` runs from now.
    pub fn of(budget: Budget) -> Rest {
        Rest {
            budget,
            ends: Instant::now() + budget.max_time,
        }
    }

    /// The budget with the time that is left, for a read that keeps its own.
    pub(crate) fn left(self) -> Budget {
        Budget {
            max_time: self.ends.saturating_duration_since(Instant::now()),
            ..self.budget
        }
    }

    /// What `reads` gives as an extra of an answer (docs/spec/api.md#extras): it has the first half of the time that is left,
    /// and the word of `missing` stands in its place where this or another limit of the budget ends it.
    pub(crate) async fn extra<T, E: Unfit>(
        self,
        reads: impl AsyncFnOnce(Rest) -> Result<T, E>,
    ) -> Result<Result<T, MissingWord>, E> {
        let rest = self.half();
        // as `within`: with no time left the reads do not start
        if rest.ends <= Instant::now() {
            return Ok(Err(MissingWord::OverBudget));
        }
        match tokio::time::timeout_at(rest.ends.into(), reads(rest)).await {
            Err(_) => Ok(Err(MissingWord::OverBudget)),
            Ok(Err(e)) => match e.absent() {
                Some(MissingWord::NotRead) => {
                    tracing::warn!(error = %e, "a part of an answer is not read; the answer says so");
                    Ok(Err(MissingWord::NotRead))
                }
                Some(word) => Ok(Err(word)),
                None => Err(e),
            },
            Ok(Ok(read)) => Ok(Ok(read)),
        }
    }

    /// The first half of the time that is left, for several reads that share one part of it.
    pub(crate) fn half(self) -> Rest {
        let now = Instant::now();
        let left = self.ends.saturating_duration_since(now);
        Rest {
            budget: self.budget,
            ends: now + left / 2,
        }
    }

    /// What `reads` gives, or `Limit::Time` at the end of the time, also for its reads of PostgreSQL; with none left it
    /// does not start.
    pub(crate) async fn within<T>(
        self,
        reads: impl Future<Output = Result<T, LookupError>>,
    ) -> Result<T, LookupError> {
        if self.ends <= Instant::now() {
            return Err(late("the time of the request"));
        }
        tokio::time::timeout_at(self.ends.into(), reads)
            .await
            .unwrap_or_else(|_| Err(late("the time of the request")))
    }
}

/// An error of a read that can have passed a limit of its budget.
pub(crate) trait Unfit: std::fmt::Display {
    fn absent(&self) -> Option<MissingWord>;
}

impl Unfit for LookupError {
    fn absent(&self) -> Option<MissingWord> {
        match self {
            _ if self.limit().is_some() => Some(MissingWord::OverBudget),
            LookupError::Store(_) => Some(MissingWord::NotRead),
            _ => None,
        }
    }
}

impl Unfit for ReadError {
    fn absent(&self) -> Option<MissingWord> {
        match self {
            ReadError::QueryTooBroad { .. } => Some(MissingWord::OverBudget),
            ReadError::Store(_) => Some(MissingWord::NotRead),
            _ => None,
        }
    }
}

/// The error of a read that the time of its request ended.
fn late(what: &str) -> LookupError {
    unread(what, clickhouse::error::Error::TimedOut)
}

pub(crate) fn unread(what: &str, source: clickhouse::error::Error) -> LookupError {
    LookupError::Store(bigbrotr_store::Error::of_clickhouse(
        format!("read {what}"),
        source,
    ))
}

/// `refused` for a read under the relay of `url`.
pub(crate) fn of_relay(
    e: LookupError,
    url: &RelayUrl,
    budget: Budget,
    fix: Vec<String>,
) -> ReadError {
    match e {
        LookupError::NoRelay => ReadError::NoRelay { url: url.clone() },
        e => refused(e, Sought::Relay, Some(budget), fix),
    }
}

/// The error of a lookup of `what` that ran under `budget` (`None`: under the limits of SQL). `fix` is for a read that
/// did not fit it.
pub(crate) fn refused(
    e: LookupError,
    what: Sought,
    budget: Option<Budget>,
    fix: Vec<String>,
) -> ReadError {
    let cause = match e.limit() {
        Some(Limit::Rows) => TooBroad::Rows,
        Some(Limit::Time) => TooBroad::Time,
        Some(Limit::Memory) => TooBroad::Memory,
        None => return from_lookup(e, what),
    };
    ReadError::QueryTooBroad { budget, cause, fix }
}

#[cfg(test)]
mod tests;
