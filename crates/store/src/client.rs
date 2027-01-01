//! The ClickHouse client of this program: every statement goes through it, but those of `Client::unplaced`. ClickHouse
//! runs a number of statements at one time and refuses the next one, whose it is, so each part of a role has places of
//! its own (`Places`): a statement waits in the process for a place of its part, in the order of arrival. A statement
//! that ClickHouse refuses all the same never ran: it keeps its place, waits and goes out again
//! (docs/spec/deploy.md#places).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::clock;
use clickhouse::error::{Error, Result};
use clickhouse::query::{BytesCursor, RowCursor};
use clickhouse::sql::Bind;
use clickhouse::{QuerySummary, Row, RowOwned, RowRead, RowWrite};
use prometheus_client::metrics::counter::Counter;
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::reach::First;

/// The waits between two tries of a statement that was refused: they double from the first to the second (start values).
const AGAIN: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(2));
/// A wait is said in the log once it is this long, then at each `SAID_EVERY` (start values).
const SAID_AFTER: Duration = Duration::from_secs(5);
const SAID_EVERY: Duration = Duration::from_secs(60);

/// The statements that a part of the program sends at one time. Those of serve follow the limits of its two logins
/// (`Store::login_most`, `Places::operator`, `Places::visitors`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Places {
    /// The part, as docs/spec/deploy.md#places names it.
    pub part: &'static str,
    pub most: usize,
}

impl Places {
    /// The inserts that an epoch sends at one time: a locator insert has 2 s, a wait for a place of its lane included.
    /// Those of live are the copies and the four locators; history writes the rows of every other table too.
    pub const LIVE: Places = Places::new("collect: the chain of live", 6);
    pub const HISTORY: Places = Places::new("collect: the chain of history", 8);
    pub const HISTORY_READS: Places = Places::new("collect: the reads of history", 4);
    /// The known read and the read of a need list, one of each at one time (docs/spec/collect.md#known-read): the reads
    /// of history can take minutes.
    pub const KNOWN_READS: Places = Places::new("collect: the known reads", 2);
    pub const COLLECT_TICKS: Places = Places::new("collect: its ticks", 2);
    pub const CENSUS: Places = Places::new("census", 4);
    pub const MAINTAIN_TICKS: Places = Places::new("maintain: its ticks", 2);
    pub const JOBS: Places = Places::new("maintain: its jobs", 4);
    /// A command, the start of a role, the look of a role at its engines, and what the engine has not ended yet when
    /// its client has. The engine keeps them free beside the places of the roles.
    pub const COMMANDS: Places = Places::new("commands", 8);

    /// Every part with a number of its own.
    pub const FIXED: [Places; 9] = [
        Places::LIVE,
        Places::HISTORY,
        Places::HISTORY_READS,
        Places::KNOWN_READS,
        Places::COLLECT_TICKS,
        Places::CENSUS,
        Places::MAINTAIN_TICKS,
        Places::JOBS,
        Places::COMMANDS,
    ];

    const fn new(part: &'static str, most: usize) -> Places {
        Places { part, most }
    }

    /// The requests with a token, on a login that takes `most`: a quarter is for the people who read beside serve as the
    /// same login.
    pub fn operator(most: usize) -> Places {
        let of_people = (most / 4).max(1);
        let most = most.saturating_sub(of_people).max(1);
        Places::new("serve: the requests with a token", most)
    }

    /// The requests without a token, on a login that takes `most`: serve alone has it.
    pub fn visitors(most: usize) -> Places {
        Places::new("serve: the requests without a token", most.max(1))
    }
}

/// What ClickHouse refused to this process because every place was taken. Clones share it.
#[derive(Clone, Default)]
pub struct Refusals(Arc<Refused>);

#[derive(Default)]
struct Refused {
    total: Counter,
    /// The statements that wait now, by the order of their first refusal: the part, and the time of it in Unix ms.
    waiting: Mutex<BTreeMap<u64, (&'static str, i64)>>,
    next: AtomicU64,
    said: Mutex<Option<Instant>>,
}

impl fmt::Debug for Refusals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refusals")
            .field("total", &self.total())
            .field("since_ms", &self.since_ms())
            .finish()
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Refusals {
    /// Each refusal so far, those of one statement one by one.
    pub fn total(&self) -> u64 {
        self.0.total.get()
    }

    pub(crate) fn counter(&self) -> Counter {
        self.0.total.clone()
    }

    /// Since when the oldest statement that is refused now waits, Unix ms.
    pub fn since_ms(&self) -> Option<i64> {
        lock(&self.0.waiting).values().next().map(|(_, ms)| *ms)
    }

    /// The same for the statements of `part`.
    fn since_ms_of(&self, part: &str) -> Option<i64> {
        let waiting = lock(&self.0.waiting);
        waiting
            .values()
            .find(|(of, _)| *of == part)
            .map(|(_, ms)| *ms)
    }

    fn wait(&self, part: &'static str) -> Waiting {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.0.waiting).insert(id, (part, clock::now_ms()));
        Waiting {
            refusals: self.clone(),
            id,
            part,
            since: Instant::now(),
            next: AGAIN.0,
        }
    }

    /// Whether this moment is one for a line of the log: one line for the process, whatever the number of statements.
    fn says_now(&self, waited: Duration) -> bool {
        let mut said = lock(&self.0.said);
        let is_due = waited >= SAID_AFTER && said.is_none_or(|at| at.elapsed() >= SAID_EVERY);
        if is_due {
            *said = Some(Instant::now());
        }
        is_due
    }
}

/// A statement that was refused, until it ran or its caller went.
struct Waiting {
    refusals: Refusals,
    id: u64,
    part: &'static str,
    since: Instant,
    next: Duration,
}

impl Waiting {
    /// The wait before the next try; `None` once it is longer than what is `left`.
    fn next(&mut self, left: Option<Duration>) -> Option<Duration> {
        self.refusals.0.total.inc();
        let waited = self.since.elapsed();
        if self.refusals.says_now(waited) {
            tracing::warn!(
                part = self.part,
                waited_s = waited.as_secs(),
                "ClickHouse runs as many statements as it takes and refuses this one, which waits and goes out again"
            );
        }
        let wait = self.next;
        self.next = (wait * 2).min(AGAIN.1);
        left.is_none_or(|left| wait <= left).then_some(wait)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        lock(&self.refusals.0.waiting).remove(&self.id);
    }
}

/// ClickHouse, or the login, runs as many statements as it takes (`TOO_MANY_SIMULTANEOUS_QUERIES`): this one never ran.
pub(crate) fn is_refused(e: &Error) -> bool {
    matches!(e, Error::BadResponse(text) if text.starts_with("Code: 202."))
}

/// A client with the places of one part. Clones share the places, whatever their settings.
#[derive(Clone)]
pub struct Client {
    ch: Arc<clickhouse::Client>,
    part: &'static str,
    places: Arc<Semaphore>,
    /// How long a statement waits, for its place and then after a refusal; `None`: until it runs or its caller goes.
    patience: Option<Duration>,
    /// Whether a refused statement ends with its patience also when it went out again and its answer is not there yet: a
    /// read, for an insert that ClickHouse took runs to its end.
    is_read: bool,
    refusals: Refusals,
    /// The first contact with the engine, which the first statement makes; `None`: no statement waits for one.
    first: Option<Arc<First>>,
}

impl Client {
    pub(crate) fn new(ch: clickhouse::Client, places: Places) -> Client {
        Client {
            ch: Arc::new(ch),
            part: places.part,
            places: Arc::new(Semaphore::new(places.most)),
            patience: None,
            is_read: false,
            refusals: Refusals::default(),
            first: None,
        }
    }

    #[must_use]
    pub(crate) fn after(mut self, first: First) -> Client {
        self.first = Some(Arc::new(first));
        self
    }

    /// Once the engine has answered this client.
    pub(crate) async fn reached(&self) -> Result<()> {
        match &self.first {
            Some(first) => Box::pin(first.with(&self.ch)).await,
            None => Ok(()),
        }
    }

    /// The same login with the places `places`, new ones: no statement of this client waits for one of the other.
    #[must_use]
    pub fn with_places(&self, places: Places) -> Client {
        Client {
            part: places.part,
            places: Arc::new(Semaphore::new(places.most)),
            ..self.clone()
        }
    }

    #[must_use]
    pub(crate) fn with_refusals(mut self, refusals: Refusals) -> Client {
        self.refusals = refusals;
        self
    }

    /// For the reads of a request that has the time `left`: a statement waits a little less, for its place and after a
    /// refusal together. So the refusal comes before the end of the request, which then says it.
    #[must_use]
    pub(crate) fn for_reads(mut self, left: Duration) -> Client {
        self.is_read = true;
        self.patience = Some(left - left / 20);
        self
    }

    /// Since when the oldest statement of this part waits after a refusal, Unix ms.
    pub(crate) fn refused_since_ms(&self) -> Option<i64> {
        self.refusals.since_ms_of(self.part)
    }

    /// The client under this one, for a statement that takes no place and is not sent again: the look at an engine, the
    /// list of what runs, and the data of a test.
    pub fn unplaced(&self) -> &clickhouse::Client {
        &self.ch
    }

    fn change(&self, change: impl FnOnce(clickhouse::Client) -> clickhouse::Client) -> Client {
        Client {
            ch: Arc::new(change((*self.ch).clone())),
            ..self.clone()
        }
    }

    #[must_use]
    pub fn with_setting(self, name: impl Into<String>, value: impl Into<String>) -> Client {
        self.change(|ch| ch.with_setting(name, value))
    }

    #[must_use]
    pub(crate) fn with_auth(&self, user: &str, password: &str) -> Client {
        self.change(|ch| ch.with_user(user).with_password(password))
    }

    pub(crate) fn get_setting(&self, name: &str) -> Option<&str> {
        self.ch.get_setting(name)
    }

    pub fn query(&self, sql: &str) -> Query {
        self.of(self.ch.query(sql))
    }

    pub fn query_raw(&self, sql: &str) -> Query {
        self.of(self.ch.query_raw(sql))
    }

    fn of(&self, query: clickhouse::query::Query) -> Query {
        Query {
            query: Box::new(query),
            client: self.clone(),
        }
    }

    /// A place of this part, after the statements that came before.
    async fn place(&self) -> Result<OwnedSemaphorePermit> {
        let free = Arc::clone(&self.places).acquire_owned();
        let place = match self.patience {
            Some(most) => tokio::time::timeout(most, free).await,
            None => Ok(free.await),
        };
        match place {
            Ok(Ok(place)) => Ok(place),
            // Nothing closes the places.
            Ok(Err(_)) | Err(_) => Err(Error::BadResponse(format!(
                "Code: 202. every place of the part {:?} is taken",
                self.part
            ))),
        }
    }

    /// `send` in a place, again after each refusal, and the place, for an answer that is not at its end.
    async fn placed<T, F: Future<Output = Result<T>>>(
        &self,
        mut send: impl FnMut() -> F,
    ) -> Result<(T, OwnedSemaphorePermit)> {
        let ends = self.patience.map(|most| Instant::now() + most);
        self.reached().await?;
        let place = self.place().await?;
        let mut waiting = None;
        let mut refusal = None;
        loop {
            // On the heap: the future of a request is larger than all the others of its caller.
            let answer = Box::pin(send());
            let answer = match (refusal.take(), ends) {
                (Some(e), Some(ends)) if self.is_read => {
                    match tokio::time::timeout_at(ends.into(), answer).await {
                        Ok(answer) => answer,
                        // whatever ClickHouse says now, the refusal took the time
                        Err(_) => return Err(e),
                    }
                }
                _ => answer.await,
            };
            let e = match answer {
                Ok(done) => return Ok((done, place)),
                Err(e) if is_refused(&e) => e,
                Err(e) => return Err(e),
            };
            let waiting = waiting.get_or_insert_with(|| self.refusals.wait(self.part));
            let left = ends.map(|ends| ends.saturating_duration_since(Instant::now()));
            match waiting.next(left) {
                Some(wait) => tokio::time::sleep(wait).await,
                None => return Err(e),
            }
            refusal = Some(e);
        }
    }

    /// One statement in a place whose request `send` makes, for a body that is no slice of rows: `send` makes it again
    /// from its start after a refusal.
    pub(crate) async fn sent<T, F: Future<Output = Result<T>>>(
        &self,
        send: impl FnMut() -> F,
    ) -> Result<T> {
        Ok(self.placed(send).await?.0)
    }

    /// One `INSERT` of `rows` into `table`, with these settings of its own.
    pub async fn insert<T: Row + RowWrite>(
        &self,
        table: &str,
        rows: &[&T::Value<'_>],
        settings: &[(&str, &str)],
    ) -> Result<()> {
        self.sent(|| async {
            // The check of the types that the client library does first knows no tuple with names (`copy_changes.first`). The
            // names of the columns go in the statement, and a wrong type is seen where a test reads back what it wrote.
            let ch = (*self.ch).clone().with_validation(false);
            let mut insert = ch.insert::<T>(table).await?;
            for (name, value) in settings {
                insert = insert.with_setting(*name, *value);
            }
            for row in rows {
                insert.write(row).await?;
            }
            insert.end().await
        })
        .await
    }
}

/// One statement, with the methods of `clickhouse::query::Query` that the program uses.
#[derive(Clone)]
#[must_use]
pub struct Query {
    query: Box<clickhouse::query::Query>,
    client: Client,
}

impl Query {
    fn with(
        self,
        change: impl FnOnce(clickhouse::query::Query) -> clickhouse::query::Query,
    ) -> Query {
        Query {
            query: Box::new(change(*self.query)),
            client: self.client,
        }
    }

    #[track_caller]
    pub fn bind(self, value: impl Bind) -> Query {
        self.with(|q| q.bind(value))
    }

    pub fn param(self, name: &str, value: impl Serialize) -> Query {
        self.with(|q| q.param(name, value))
    }

    pub fn with_setting(self, name: impl Into<String>, value: impl Into<String>) -> Query {
        self.with(|q| q.with_setting(name, value))
    }

    pub async fn execute(self) -> Result<()> {
        let send = || (*self.query).clone().execute();
        self.client.sent(send).await
    }

    /// The rows one after the other. The statement goes out at the first of them, and holds its place until the `RowStream`
    /// drop: a caller that sends another statement meanwhile takes two.
    pub fn fetch<T>(self) -> RowStream<T> {
        RowStream::Asked(Box::new(self))
    }

    pub async fn fetch_all<T: RowOwned + RowRead>(self) -> Result<Vec<T>> {
        let mut rows = self.fetch::<T>();
        let mut all = Vec::new();
        while let Some(row) = rows.next().await? {
            all.push(row);
        }
        Ok(all)
    }

    pub async fn fetch_optional<T: RowOwned + RowRead>(self) -> Result<Option<T>> {
        self.fetch::<T>().next().await
    }

    pub async fn fetch_one<T: RowOwned + RowRead>(self) -> Result<T> {
        self.fetch_optional().await?.ok_or(Error::RowNotFound)
    }

    /// The bytes of the answer in `format`, once the engine has begun it.
    pub async fn fetch_bytes(self, format: &str) -> Result<Bytes> {
        let begun = || async {
            let mut cursor = (*self.query).clone().fetch_bytes(format)?;
            let first = cursor.next().await?;
            Ok((cursor, first))
        };
        let ((cursor, first), place) = self.client.placed(begun).await?;
        Ok(Bytes {
            cursor,
            first,
            _place: place,
        })
    }
}

/// The rows of a statement (`Query::fetch`).
pub enum RowStream<T> {
    Asked(Box<Query>),
    Begun {
        cursor: Box<RowCursor<T>>,
        _place: OwnedSemaphorePermit,
    },
}

impl<T: RowOwned + RowRead> RowStream<T> {
    /// The next row; `None` after the last.
    pub async fn next(&mut self) -> Result<Option<T>> {
        let query = match self {
            RowStream::Begun { cursor, .. } => return cursor.next().await,
            RowStream::Asked(query) => query,
        };
        let begun = || async {
            let mut cursor = (*query.query).clone().fetch::<T>()?;
            let first = cursor.next().await?;
            Ok((cursor, first))
        };
        let ((cursor, first), place) = query.client.placed(begun).await?;
        *self = RowStream::Begun {
            cursor: Box::new(cursor),
            _place: place,
        };
        Ok(first)
    }
}

impl<T> RowStream<T> {
    /// What the engine says that the statement read, once it has begun its answer.
    pub fn summary(&self) -> Option<&QuerySummary> {
        match self {
            RowStream::Asked(_) => None,
            RowStream::Begun { cursor, .. } => cursor.summary(),
        }
    }
}

/// The bytes of an answer (`Query::fetch_bytes`).
pub struct Bytes {
    cursor: BytesCursor,
    first: Option<bytes::Bytes>,
    _place: OwnedSemaphorePermit,
}

impl Bytes {
    /// The next part; `None` after the last.
    pub async fn next(&mut self) -> Result<Option<bytes::Bytes>> {
        match self.first.take() {
            Some(first) => Ok(Some(first)),
            None => self.cursor.next().await,
        }
    }

    /// The whole answer.
    pub async fn collect(mut self) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        while let Some(part) = self.next().await? {
            all.extend_from_slice(&part);
        }
        Ok(all)
    }

    pub fn summary(&self) -> Option<&QuerySummary> {
        self.cursor.summary()
    }

    #[cfg(feature = "testkit")]
    pub fn received_bytes(&self) -> u64 {
        self.cursor.received_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a read that ClickHouse refused is refused at the end of the time of its request, also when it went out again
    // and no answer is there: its caller never takes it for a read that needs more time. Source of truth:
    // docs/spec/api.md#budget (`503 busy`), and the answers that this test gives, a refusal and then none.
    #[tokio::test]
    async fn a_late_answer_leaves_the_refusal() {
        let left = Duration::from_millis(500);
        let client = clickhouse::Client::default();
        let client = Client::new(client, Places::CENSUS).for_reads(left);
        let mut is_first = true;
        let send = || {
            let is_first = std::mem::take(&mut is_first);
            async move {
                if !is_first {
                    std::future::pending::<()>().await;
                }
                Err::<(), Error>(Error::BadResponse("Code: 202. refused".to_owned()))
            }
        };
        let answer = tokio::time::timeout(left, client.placed(send)).await;
        assert!(is_refused(
            &answer.expect("the refusal comes first").unwrap_err()
        ));
    }
}
