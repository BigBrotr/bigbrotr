//! The limits under which a lookup reads (docs/spec/api.md#budget). The query core gives its budget with the store, and
//! every ClickHouse statement of the lookup carries it; the CLI gives the store alone, and the profile of its
//! ClickHouse user holds, as for `bigbrotr sql`.

use std::future::Future;
use std::time::{Duration, Instant};

use bigbrotr_core::url::RelayUrl;
use clickhouse::error::Error as Engine;

use super::LookupError;
use crate::reading::Reading;
use crate::{Error, Store};

/// The limits of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The rows that one statement may read. `None`: the profile of the user holds the limits of a statement and takes
    /// no setting (`readonly = 1`), so a statement carries none.
    pub max_rows_to_read: Option<u64>,
    /// The time of all the statements together: each carries what is left of it.
    pub max_time: Duration,
}

/// The limit at which ClickHouse, or the end of the time of the request, stopped a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Rows,
    Time,
    /// The memory of one query of the ClickHouse user.
    Memory,
}

/// How the error of a query over its own `max_memory_usage` starts (measured on 26.8.59).
const QUERY_MEMORY: &str = "Code: 241. DB::Exception: Query memory limit exceeded";

impl Limit {
    /// The limit that `e` names; `None` for every other error.
    pub fn of(e: &Engine) -> Option<Limit> {
        match e {
            Engine::TimedOut => Some(Limit::Time),
            // TOO_MANY_ROWS, TIMEOUT_EXCEEDED
            Engine::BadResponse(text) if text.starts_with("Code: 158.") => Some(Limit::Rows),
            Engine::BadResponse(text) if text.starts_with("Code: 159.") => Some(Limit::Time),
            // MEMORY_LIMIT_EXCEEDED is one code for three limits. Over the memory of the user or of the server
            // ("User memory limit exceeded", "(total) memory limit exceeded") the queries beside this one count too:
            // the same read can pass later.
            Engine::BadResponse(text) if text.starts_with(QUERY_MEMORY) => Some(Limit::Memory),
            _ => None,
        }
    }
}

impl LookupError {
    /// The limit that stopped the lookup; `None` for every other error.
    pub fn limit(&self) -> Option<Limit> {
        match self {
            LookupError::Store(Error::ClickHouse { source, .. }) => Limit::of(source),
            _ => None,
        }
    }
}

/// The store as one lookup reads it: with the limits of a request (`Door::limited`), or with none, from a `&Store`.
#[derive(Clone, Copy)]
pub struct Door<'s> {
    pub(super) store: &'s Store,
    /// `max_rows_to_read`, and the end of the time.
    limits: Option<(Option<u64>, Instant)>,
    /// Whether the reader sees no secret path of a relay (docs/spec/api.md#access).
    pub(super) hides_paths: bool,
}

impl<'s> From<&'s Store> for Door<'s> {
    fn from(store: &'s Store) -> Door<'s> {
        Door {
            store,
            limits: None,
            hides_paths: false,
        }
    }
}

impl<'s> Door<'s> {
    /// `store` under `limits`: their time runs from now.
    pub fn limited(store: &'s Store, limits: Limits) -> Door<'s> {
        Door {
            store,
            limits: Some((limits.max_rows_to_read, Instant::now() + limits.max_time)),
            hides_paths: false,
        }
    }

    /// For a reader who sees no secret path: a part of one finds nothing. The documents hold the paths as they are.
    #[must_use]
    pub fn hiding_paths(self) -> Door<'s> {
        Door {
            hides_paths: true,
            ..self
        }
    }

    /// `NoRelay`, the answer for a URL that the registry does not hold, when the reader sees no secret path and `url` has
    /// one. It takes no read, so it is one answer for a relay that the registry holds and for any other.
    pub fn finds(&self, url: &RelayUrl) -> Result<(), LookupError> {
        if self.hides_paths && url.secret_path() {
            return Err(LookupError::NoRelay);
        }
        Ok(())
    }

    /// The ClickHouse client of the store for the next statement, which it sends with the limits: the rows, and the
    /// time that is left.
    pub(crate) fn clickhouse(&self) -> Reading {
        let client = self.store.clickhouse().clone();
        let Some((Some(rows), ends)) = self.limits else {
            return client.into();
        };
        // whole seconds, at least 1: 0 is no limit, and the profile of `reader` refuses it
        let left = ends.saturating_duration_since(Instant::now());
        let seconds = left.as_secs_f64().ceil().max(1.0);
        client
            .with_setting("max_rows_to_read", rows.to_string())
            .with_setting("read_overflow_mode", "throw")
            .with_setting("max_execution_time", format!("{seconds}"))
            .with_setting("timeout_overflow_mode", "throw")
            .into()
    }

    /// What `lookup` gives, or `Limit::Time` at the end of the time: also the reads of PostgreSQL end with it. A
    /// request with no time left starts no statement.
    pub(crate) async fn within<T>(
        self,
        lookup: impl Future<Output = Result<T, LookupError>>,
    ) -> Result<T, LookupError> {
        let Some((_, ends)) = self.limits else {
            return lookup.await;
        };
        let late = || {
            LookupError::Store(Error::ClickHouse {
                at: "read inside the time of the request".to_owned(),
                source: Engine::TimedOut,
            })
        };
        if ends <= Instant::now() {
            return Err(late());
        }
        tokio::time::timeout_at(ends.into(), lookup)
            .await
            .unwrap_or_else(|_| Err(late()))
    }
}
