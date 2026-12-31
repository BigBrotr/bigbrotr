//! The reads of one resource (docs/spec/api.md#query-core): the scan for one event, one relay, the relay list, and the
//! checks and the readings of a relay. Each is a lookup of the store, which holds its statements and its cursor: a
//! method here gives it the limits of the request and turns its refusal into an error of the core.

use std::time::{Duration, Instant};

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{
    CheckItem, ChecksDoc, EventDoc, MissingWord, Nip11VersionDoc, Nip11VersionsDoc, ProblemField,
    ReadingsDoc, RelayCountsDoc, RelayDoc, RelaysBy, RelaysDoc, Sought,
};
use bigbrotr_core::time::{Axis, Time};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::lookup::{
    self, Candidates, CheckFilter, Collections, Door, Limit, Limits, LookupError, ReadingFilter,
    RelayFilter,
};
use bigbrotr_store::writer::{CertRow, CheckRow, DocRow, IpInfoRow};

use crate::cost::costed;
use crate::filter::{MAX_LIMIT, invalid};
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

/// What can be enough where the time of the request ended before a read that its filter does not make longer.
pub(crate) const AGAIN: &str = "send the same request again";

/// The limits of SQL, those of the profile `bb_reader`: no row limit, and its `max_execution_time`.
pub(crate) const SQL: Budget = Budget {
    max_rows_to_read: u64::MAX,
    max_time: Duration::from_secs(600),
};

impl Query {
    /// The event `id` from a read of `events` by `created_at` from `since` (Unix seconds): the way to an event while
    /// `id_index` is rebuilt (`event --scan`, docs/spec/api.md#res-event). It reads whole months, so it has no budget:
    /// the limits are those of SQL (docs/spec/api.md#budget).
    pub async fn event_scan(&self, id: &EventId, since: u64) -> Result<EventDoc, ReadError> {
        let refused = |e| refused(e, Sought::Event, None, vec!["a later since".to_owned()]);
        let mut doc = lookup::event_scan(&self.store, id, since)
            .await
            .map_err(refused)?
            .doc;
        let whole = Box::pin(self.complete(&mut doc, Rest::of(SQL))).await;
        whole.map_err(refused)?;
        Ok(doc)
    }

    /// The relay of `url`, any address of it (docs/spec/api.md#res-relay).
    pub async fn relay(&self, url: &RelayUrl, budget: Budget) -> Result<RelayDoc, ReadError> {
        let rest = Rest::of(budget);
        let refused = |e| of_relay(e, url, budget, vec![USE_SQL.to_owned()]);
        let found = lookup::relay_id(self.door(rest), url, &self.collect).await;
        let all = match self.known(found.map_err(refused)).await? {
            Some(_) => self.not_counted(),
            None => Collections::default(),
        };
        lookup::relay_with(self.door(rest), url, &self.collect, Wall.now_ms(), &all)
            .await
            .map(|doc| self.give(doc))
            .map_err(refused)
    }

    /// What no job counts of a relay: each field says that it is not there yet.
    fn not_counted(&self) -> Collections {
        if !self.collect.runs {
            return Collections::default();
        }
        let fields = [
            "events_30d",
            "days",
            "seen_on_no_other",
            "removals",
            "arrived_first",
            "history",
        ];
        Collections {
            missing: fields.map(|f| (f, MissingWord::NotYet)).to_vec(),
            events: Some(Err(MissingWord::NotYet)),
            reach: Err(MissingWord::NotYet),
            declared_by: Err(MissingWord::NotYet),
            dm_without_auth: Err(MissingWord::NotYet),
            ..Collections::default()
        }
    }

    /// Whether `url`, no relay of the registry, waits for its first check. A read of PostgreSQL alone. No reader who sees
    /// no secret path learns that a URL with one is known here.
    pub(crate) async fn waits(&self, url: &RelayUrl) -> Result<bool, ReadError> {
        if self.hides_paths && url.secret_path() {
            return Ok(false);
        }
        let coordination = self.coordination.lock().await;
        let waits = coordination.waits_for_validation(url).await;
        waits.map_err(ReadError::Store)
    }

    /// `read` of a relay, whose error for a URL that the registry does not hold says whether it waits for its first
    /// check.
    pub(crate) async fn known<T>(&self, read: Result<T, ReadError>) -> Result<T, ReadError> {
        match read {
            Err(ReadError::NoRelay { url }) if self.waits(&url).await? => {
                Err(ReadError::RelayWaits { url })
            }
            read => read,
        }
    }

    /// The page of the relays of `filter` after the cursor `after`, a `next` of this list
    /// (docs/spec/api.md#res-relays). A cursor holds the value and the place of the last item, so a relay whose value
    /// changes between two pages can come twice or not at all, and no page fails.
    pub async fn relays(
        &self,
        filter: &RelayFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<RelaysDoc, ReadError> {
        costed(budget, async {
            let limit = rows(limit)?;
            let rest = Rest::of(budget);
            let filter = &self.started(filter);
            let all = self.not_counted();
            let (door, now_ms) = (self.door(rest), Wall.now_ms());
            lookup::relays_with(door, &self.collect, filter, limit, after, now_ms, &all)
                .await
                .map(|doc| self.give(doc))
                .map_err(|e| refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]))
        })
        .await
    }

    /// `filter` with the scope and the order that the list and the counts give it where it names none.
    pub fn started(&self, filter: &RelayFilter) -> RelayFilter {
        filter.started(&self.collect)
    }

    /// The page of the URLs that are found and not validated, after the cursor `after`.
    pub async fn candidates(
        &self,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<Candidates, ReadError> {
        let limit = rows(limit)?;
        lookup::candidates(&self.store, limit, after)
            .await
            .map_err(|e| refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]))
    }

    /// The collected relays whose URL is no secret, by URL.
    pub async fn collected_relays(&self) -> Result<Vec<RelayUrl>, ReadError> {
        let door = self.door(Rest::of(Budget::OPERATOR));
        Ok(lookup::collected_relays(door, &self.collect).await?)
    }

    /// The number of relays of `filter` per value of `by`, with their distinct addresses (docs/spec/api.md#res-relays).
    pub async fn relay_counts(
        &self,
        filter: &RelayFilter,
        by: RelaysBy,
        budget: Budget,
    ) -> Result<RelayCountsDoc, ReadError> {
        let rest = Rest::of(budget);
        let read = async || {
            let door = self.door(rest);
            lookup::relay_counts(door, &self.collect, filter, by, Wall.now_ms()).await
        };
        let counts = async {
            match &self.shared {
                None => read().await,
                Some(shared) => {
                    let place = shared.relay_counts.place(&format!("{filter:?} {by:?}"));
                    place.get_or_try_init(|| Box::pin(read())).await.cloned()
                }
            }
        };
        // the wait for the read of another caller is of the time of the request too
        rest.within(counts)
            .await
            .map_err(|e| refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]))
    }

    /// The page of the versions of the NIP-11 document of the relay of `url`, the one it gave last first (`-/nip11`,
    /// docs/spec/api.md#res-relay).
    pub async fn nip11(
        &self,
        url: &RelayUrl,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<Nip11VersionsDoc, ReadError> {
        costed(budget, async {
            let limit = rows(limit)?;
            let door = self.door(Rest::of(budget));
            let doc = lookup::nip11(door, url, limit, after, Wall.now_ms())
                .await
                .map(|doc| self.give(doc))
                .map_err(|e| of_relay(e, url, budget, vec![USE_SQL.to_owned()]));
            self.known(doc).await
        })
        .await
    }

    /// The version `sha256` of the NIP-11 document of the relay of `url` (`-/nip11/{sha256}`).
    pub async fn nip11_version(
        &self,
        url: &RelayUrl,
        sha256: [u8; 32],
        budget: Budget,
    ) -> Result<Nip11VersionDoc, ReadError> {
        let doc = lookup::nip11_version(self.door(Rest::of(budget)), url, sha256)
            .await
            .map(|doc| self.give(doc))
            .map_err(|e| match e {
                LookupError::NotFound => from_lookup(e, Sought::Nip11),
                e => of_relay(e, url, budget, vec![USE_SQL.to_owned()]),
            });
        self.known(doc).await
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
        costed(budget, async {
            let limit = rows(limit)?;
            in_order(filter.since, filter.until, after)?;
            let door = self.door(Rest::of(budget));
            let doc = lookup::checks(door, url, filter, limit, after, Wall.now_ms())
                .await
                .map(|doc| self.give(doc))
                .map_err(|e| {
                    let add = filter.kind.is_none().then_some("add type");
                    let fix = add.into_iter().chain(["narrow since/until", USE_SQL]);
                    of_relay(e, url, budget, fix.map(str::to_owned).collect())
                });
            self.known(doc).await
        })
        .await
    }

    /// The page of the readings of the address `url`, newest first (`-/readings`, docs/spec/api.md#res-relay).
    pub async fn readings(
        &self,
        url: &RelayUrl,
        filter: &ReadingFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<ReadingsDoc, ReadError> {
        costed(budget, async {
            let limit = rows(limit)?;
            in_order(filter.since, filter.until, after)?;
            let door = self.door(Rest::of(budget));
            let doc = lookup::readings(door, url, filter, limit, after, Wall.now_ms())
                .await
                .map(|doc| self.give(doc))
                .map_err(|e| {
                    let fix = ["narrow since/until", USE_SQL].map(str::to_owned);
                    of_relay(e, url, budget, fix.into())
                });
            self.known(doc).await
        })
        .await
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

/// The value of the filter `country`, in any case: an ISO 3166 code of two letters.
pub fn country_code(text: &str) -> Result<String, String> {
    let is_code = text.len() == 2 && text.bytes().all(|b| b.is_ascii_alphabetic());
    let code = is_code.then(|| text.to_ascii_uppercase());
    code.ok_or_else(|| "not a country code of two letters, as DE".to_owned())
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

    /// The budget with the time that is left, for a read that keeps its own.
    pub(crate) fn left(self) -> Budget {
        Budget {
            max_time: self.ends.saturating_duration_since(Instant::now()),
            ..self.budget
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

/// Refuses a range on this installation's clock that ends before it begins (docs/spec/api.md#time-values). Page 1 alone:
/// a later page has the bounds of its cursor, and a span back from its own time could pass `until`.
fn in_order(
    since: Option<Time>,
    until: Option<Time>,
    after: Option<&str>,
) -> Result<(), ReadError> {
    let now_ms = Wall.now_ms();
    let at = |t: Time| t.resolve(Axis::Clock, now_ms);
    match since.zip(until) {
        Some((since, until)) if after.is_none() && at(since) > at(until) => {
            Err(invalid(vec![ProblemField::new(
                "since",
                "it is after until".to_owned(),
            )]))
        }
        _ => Ok(()),
    }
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

/// The items of `rows`, the checks of one relay that no round stores (`relay check`), in the words of `Query::checks`,
/// with the documents, the certificates and the places that they name.
pub fn checks_by_hand(
    rows: &[CheckRow],
    stored: (&[DocRow], &[CertRow], &[IpInfoRow]),
) -> Result<Vec<CheckItem>, ReadError> {
    lookup::checks_by_hand(rows, stored).map_err(|e| from_lookup(e, Sought::Relay))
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
    ReadError::QueryTooBroad {
        budget,
        cause,
        fix,
        fits: None,
    }
}

#[cfg(test)]
mod tests;
