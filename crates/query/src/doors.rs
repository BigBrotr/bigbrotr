//! The reads of one resource (docs/spec/api.md#query-core): the scan for one event, one relay, the relay list, and the
//! checks and the sessions of a relay. Each is a lookup of the store, which holds its statements and its cursor: a
//! method here gives it the limits of the request and turns its refusal into an error of the core.

use std::time::Instant;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{
    ChecksDoc, EventDoc, ProblemField, RelayDoc, RelaysDoc, SessionsDoc, Sought,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::lookup::{
    self, CheckFilter, Door, Limit, Limits, LookupError, RelayFilter, SessionFilter,
};

use crate::filter::{MAX_LIMIT, invalid};
use crate::{Budget, Query, ReadError, TooBroad, from_lookup};

/// What a client changes in every lookup that does not fit its budget.
pub(crate) const USE_SQL: &str = "use SQL for scans";

impl Query {
    /// The event `id` from a read of `events` by `created_at` from `since` (Unix seconds): the way to an event while
    /// `id_index` is rebuilt (`event --scan`, docs/spec/api.md#res-event). It reads whole months, so it has no budget:
    /// the limits are those of SQL (docs/spec/api.md#budget).
    pub async fn event_scan(&self, id: &EventId, since: u64) -> Result<EventDoc, ReadError> {
        lookup::event_scan(&self.store, id, since, None, Wall.now_ms())
            .await
            .map(|found| found.doc)
            .map_err(|e| refused(e, Sought::Event, None, vec!["a later since".to_owned()]))
    }

    /// The relay of `url`, any address of it (docs/spec/api.md#res-relay).
    pub async fn relay(&self, url: &RelayUrl, budget: Budget) -> Result<RelayDoc, ReadError> {
        lookup::relay(self.door(budget), url, &self.collect, Wall.now_ms())
            .await
            .map_err(|e| of_relay(e, url, budget, vec![USE_SQL.to_owned()]))
    }

    /// The page of the relays of `filter` after the cursor `after`, a `next` of this list
    /// (docs/spec/api.md#res-relays).
    pub async fn relays(
        &self,
        filter: &RelayFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<RelaysDoc, ReadError> {
        let limit = rows(limit)?;
        let door = self.door(budget);
        lookup::relays(door, &self.collect, filter, limit, after, Wall.now_ms())
            .await
            .map_err(|e| refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]))
    }

    /// The page of the checks of the relay of `url`, newest first (`-/checks`, docs/spec/api.md#res-relay).
    pub async fn checks(
        &self,
        url: &RelayUrl,
        filter: &CheckFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<ChecksDoc, ReadError> {
        let limit = rows(limit)?;
        lookup::checks(self.door(budget), url, filter, limit, after)
            .await
            .map_err(|e| {
                let add = filter.kind.is_none().then_some("add type");
                let fix = add.into_iter().chain(["narrow since/until", USE_SQL]);
                of_relay(e, url, budget, fix.map(str::to_owned).collect())
            })
    }

    /// The page of the sessions of the address `url`, newest first (`-/sessions`, docs/spec/api.md#res-relay).
    pub async fn sessions(
        &self,
        url: &RelayUrl,
        filter: &SessionFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<SessionsDoc, ReadError> {
        let limit = rows(limit)?;
        lookup::sessions(self.door(budget), url, filter, limit, after)
            .await
            .map_err(|e| {
                // `started` is no column of the key of `sessions`
                let add = filter.method.is_none().then_some("add method");
                let fix = add.into_iter().chain([USE_SQL]);
                of_relay(e, url, budget, fix.map(str::to_owned).collect())
            })
    }

    /// The rows of `sql`, the read of `what`, inside `rest`; with no time left it is not sent.
    pub(crate) async fn read<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        what: &str,
        rest: Rest,
    ) -> Result<Vec<T>, LookupError> {
        let left = rest.ends.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(late(what));
        }
        let log = format!("query {what}");
        self.statement(sql, left, Some(rest.max_rows_to_read), log)
            .fetch_all()
            .await
            .map_err(|source| unread(what, source))
    }

    /// The store of a lookup under `budget`, whose time runs from now.
    pub(crate) fn door(&self, budget: Budget) -> Door<'_> {
        Door::limited(
            &self.store,
            Limits {
                max_rows_to_read: budget.max_rows_to_read,
                max_time: budget.max_time,
            },
        )
    }
}

/// What is left of a request beside its lookup of the store: each of its statements may read the rows of the budget,
/// all of them together take its time.
#[derive(Clone, Copy)]
pub(crate) struct Rest {
    max_rows_to_read: u64,
    ends: Instant,
}

impl Rest {
    /// The time of `budget` runs from now.
    pub(crate) fn of(budget: Budget) -> Rest {
        Rest {
            max_rows_to_read: budget.max_rows_to_read,
            ends: Instant::now() + budget.max_time,
        }
    }

    /// What `lookup` gives, or `Limit::Time` at the end of the time; with none left it does not start. For the reads of
    /// the store that take no `Door` (the finding on #2113): the rows of their statements have only the limits of the
    /// ClickHouse user.
    pub(crate) async fn within<T>(
        self,
        lookup: impl Future<Output = Result<T, LookupError>>,
    ) -> Result<T, LookupError> {
        if self.ends <= Instant::now() {
            return Err(late("the time of the request"));
        }
        tokio::time::timeout_at(self.ends.into(), lookup)
            .await
            .unwrap_or_else(|_| Err(late("the time of the request")))
    }
}

/// The error of a read that the time of its request ended.
fn late(what: &str) -> LookupError {
    unread(what, clickhouse::error::Error::TimedOut)
}

fn unread(what: &str, source: clickhouse::error::Error) -> LookupError {
    LookupError::Store(bigbrotr_store::Error::ClickHouse {
        at: format!("read {what}"),
        source,
    })
}

/// The page size of a relay list. A page of these lists holds at least one row, so its cursor always moves.
pub(crate) fn rows(limit: u16) -> Result<usize, ReadError> {
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(usize::from(limit))
    } else {
        Err(invalid(vec![ProblemField::new(
            "limit",
            format!("not a number from 1 to {MAX_LIMIT}"),
        )]))
    }
}

/// `refused` for a read under the relay of `url`.
fn of_relay(e: LookupError, url: &RelayUrl, budget: Budget, fix: Vec<String>) -> ReadError {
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
        Some(Limit::Rows) => TooBroad::RowLimit(None),
        Some(Limit::Time) => TooBroad::Time(None),
        Some(Limit::Memory) => TooBroad::Memory(None),
        None => return from_lookup(e, what),
    };
    ReadError::QueryTooBroad { budget, cause, fix }
}
