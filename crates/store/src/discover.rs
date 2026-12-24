//! The doors of discovery (docs/spec/census.md#sources): the URLs that the stored events of an insert day name, the
//! rows of a URL in the registry and the queue of candidates, the positions of a pass in `job`, and the relays that
//! the census listens to when no event with URLs is stored. `census::discover` decides what becomes a candidate.
//!
//! One pass writes at a time in an installation, the census or `bigbrotr relay discover`: a `Queue` is the job lock
//! `discover`, and every write runs on the session of that lock, so a pass that lost it writes nothing more. Two passes
//! beside each other would each count the cap of a host for themselves.

use std::collections::HashSet;
use std::time::SystemTime;

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, RelayId};
use clickhouse::query::{Query, RowCursor};
use serde::{Deserialize, Serialize};

use crate::ops::doctor::Day;
use crate::pg::Again;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::candidate::Candidate;
use crate::pg::rows::{get, job, registry as rows};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error, pg_error};

/// At most this many URLs of one event are read, the first ones (start value, docs/spec/census.md#sources).
pub const EVENT_URLS: usize = 100;
/// At most this many URL texts of one read, those that the most events name first (start value,
/// docs/spec/census.md#sources): the memory of a pass has a bound whatever a spammer writes, and a relay that many
/// events name comes before a URL of one event.
pub const READ_URLS: usize = 50_000;
/// A URL text is cut here, past the longest URL of the rules: the cut text is refused as too long.
const TEXT_CHARS: usize = 2 * bigbrotr_core::url::MAX_CHARS;
/// The events over `EVENT_URLS` of one read are named up to this many.
const CAPPED: usize = 10_000;

/// The URLs that a source of stored events holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Events {
    /// The `r` tags of kind 10002 (NIP-65).
    RelayLists,
    /// The keys of the JSON relay map in the content of kind 3.
    Contacts,
    /// The `d` tags of kind 30166 (NIP-66), of any author.
    Monitors,
    /// Each tag value that starts as a WebSocket URL, in every kind but 10002 and 30166: the relay hints of a kind 3 too.
    Links,
}

impl Events {
    /// The rows of the source. A `meta` row has no tag with a URL, and only a `full` one has content.
    fn rows(self) -> &'static str {
        match self {
            Events::RelayLists => "kind = 10002 AND level != 'meta'",
            Events::Contacts => "kind = 3 AND level = 'full'",
            Events::Monitors => "kind = 30166 AND level != 'meta'",
            Events::Links => "kind NOT IN (10002, 30166) AND level != 'meta'",
        }
    }

    /// The URL texts of one row, in their order in the event.
    fn urls(self) -> &'static str {
        match self {
            Events::RelayLists => {
                "arrayMap(t -> t[2], arrayFilter(t -> length(t) >= 2 AND t[1] = 'r', tags))"
            }
            Events::Contacts => "JSONExtractKeys(content)",
            Events::Monitors => {
                "arrayMap(t -> t[2], arrayFilter(t -> length(t) >= 2 AND t[1] = 'd', tags))"
            }
            Events::Links => {
                "arrayFilter(v -> startsWith(lower(substring(trimLeft(v), 1, 6)), 'ws://') \
                   OR startsWith(lower(substring(trimLeft(v), 1, 6)), 'wss://'), \
                 arrayFlatten(arrayMap(t -> arraySlice(t, 2), tags)))"
            }
        }
    }
}

/// A URL text as an event names it, with the first event that does, by `created_at`. Relay text: never logged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub text: String,
    /// `None` for a URL of a directory.
    pub from: Option<EventId>,
}

/// A URL text with its first event; `events`, `urls` and `capped` count only in the first row (`Store::mentions`).
#[derive(clickhouse::Row, Deserialize)]
struct MentionRow {
    text: String,
    from: [u8; 32],
    events: u64,
    urls: u64,
    capped: Vec<[u8; 32]>,
}

/// The answer of `Store::mentions`: its counts, and its URL texts part by part.
pub struct Mentions {
    /// The events of the source in the days read.
    pub events: u64,
    /// The URLs that count: at most `EVENT_URLS` of each event.
    pub urls: u64,
    /// The events with more than `EVENT_URLS` URLs, the first `CAPPED`.
    pub capped: Vec<EventId>,
    rows: RowCursor<MentionRow>,
}

impl Mentions {
    /// The next `n` URL texts; an empty part is the end.
    pub async fn next(&mut self, n: usize) -> Result<Vec<Mention>, Error> {
        let mut part = Vec::new();
        while part.len() < n {
            let row = self.rows.next().await.map_err(ch_error(MENTIONS))?;
            let Some(row) = row else { break };
            part.push(Mention {
                text: row.text,
                from: Some(EventId(row.from)),
            });
        }
        Ok(part)
    }
}

const MENTIONS: &str = "read the URLs of the stored events";

/// The position of a source in `job`: `discover:event`, `discover:nip66`, `discover:links`,
/// `discover:directory:<name>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// The last insert day read after it closed; for a directory the day of the last `GET`.
    pub ins: Day,
    /// The time of the last pass.
    pub at_ms: i64,
}

/// What `Queue::enter` wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entered {
    /// The new candidates.
    pub new: u64,
    /// The expired candidates that wait again.
    pub again: u64,
}

impl Store {
    /// The insert day of the first event of `sources`; `None` with no event.
    pub async fn first_day(&self, sources: &[Events]) -> Result<Option<Day>, Error> {
        let rows: Vec<String> = sources.iter().map(|s| format!("({})", s.rows())).collect();
        let sql = format!(
            "SELECT minOrNull(ins) FROM events WHERE {}",
            rows.join(" OR ")
        );
        let first: Option<u16> = self
            .pass_query(&sql)
            .await?
            .fetch_one()
            .await
            .map_err(ch_error("read the first insert day of a source"))?;
        Ok(first.map(Day::from))
    }

    /// The URLs that the events of `source` with an insert day from `from` to `to` name, by insert day and never by
    /// `created_at`, so an old event that arrived today is read today. Each text comes once, the ones that the most
    /// events name first.
    pub async fn mentions(&self, source: Events, from: Day, to: Day) -> Result<Mentions, Error> {
        let (rows, urls) = (source.rows(), source.urls());
        // The copies of an event that are not merged yet hold the same tags: one of them counts. Each event has one item
        // beside its URLs, so the group of that item, the first row, counts the events, those with no URL too.
        let most = READ_URLS + 1;
        let mut rows = self
            .pass_query(
                &format!(
                    "SELECT toValidUTF8(item.2) AS text, argMin(id, (created_at, id)) AS from, count() AS events, \
                       sum(least(n, {EVENT_URLS})) AS urls, \
                       groupArrayIf({CAPPED})(id, item.1 AND n > {EVENT_URLS}) AS capped \
                     FROM (SELECT id, created_at, length(named) AS n, \
                             arrayJoin(arrayConcat([(true, '')], \
                               arrayMap(v -> (false, substringUTF8(v, 1, {TEXT_CHARS})), arraySlice(named, 1, {EVENT_URLS})) \
                             )) AS item \
                           FROM (SELECT id, created_at, {urls} AS named FROM events \
                                 WHERE ins BETWEEN {from} AND {to} AND {rows} LIMIT 1 BY id)) \
                     GROUP BY item ORDER BY item.1 DESC, events DESC, item.2 LIMIT {most}"
                ),
            )
            .await?
            .fetch::<MentionRow>()
            .map_err(ch_error(MENTIONS))?;
        let counts = rows.next().await.map_err(ch_error(MENTIONS))?;
        let (events, urls, capped) =
            counts.map_or((0, 0, Vec::new()), |c| (c.events, c.urls, c.capped));
        Ok(Mentions {
            events,
            urls,
            capped: capped.into_iter().map(EventId).collect(),
            rows,
        })
    }

    /// The read `sql` of a pass of the record, with a bulk id. The census reads under the limits of a job
    /// (docs/spec/flow.md#jobs-limits). `relay discover` logs in as `reader`, whose limits are fixed: the engine refuses
    /// it those of a job, and the read runs under its own (docs/spec/flow.md#reader-limits).
    async fn pass_query(&self, sql: &str) -> Result<Query, Error> {
        let fixed: u8 = self
            .clickhouse()
            .query("SELECT readonly FROM system.settings WHERE name = 'max_memory_usage'")
            .fetch_one()
            .await
            .map_err(ch_error("read the limits of the login"))?;
        if fixed == 0 {
            return self.job_query(sql, KIND);
        }
        Ok(self.job_ids(KIND)?.tag(self.clickhouse().query(sql), KIND))
    }

    /// Runs the read `call` of a pass on the session of its `queue`: the statements of the rounds run on the shared
    /// connection of the store and would wait behind it. A pass with no queue is a command, which has no rounds.
    async fn discovery_read<'s, T, F, Fut>(
        &'s self,
        queue: Option<&'s Queue>,
        call: F,
    ) -> Result<T, Error>
    where
        F: Fn(&'s tokio_postgres::Client) -> Fut,
        Fut: Future<Output = Result<T, Error>>,
    {
        match queue {
            Some(queue) => call(&queue.lock.pg).await,
            None => self.postgres_run(Again::Always, call).await,
        }
    }

    /// Those of `urls`, in canonical form, that have a row in `relay` or `candidate`.
    pub async fn known_urls(
        &self,
        queue: Option<&Queue>,
        urls: &[&str],
    ) -> Result<HashSet<String>, Error> {
        let at = "read the known URLs";
        let found = self
            .discovery_read(queue, |pg| async move {
                pg.query(
                    "SELECT url FROM relay WHERE url = ANY($1) UNION SELECT url FROM candidate WHERE url = ANY($1)",
                    &[&urls],
                )
                .await
                .map_err(pg_error(at))
            })
            .await?;
        found.iter().map(|r| get(r, 0, at)).collect()
    }

    /// The URLs that discovery entered from `at` on, still a candidate or a relay by now: the cap of a host counts them.
    /// A URL of the seed list or of the user counts in no cap.
    pub async fn discovered_since(
        &self,
        queue: Option<&Queue>,
        at: SystemTime,
    ) -> Result<Vec<String>, Error> {
        let step = "read the URLs discovered today";
        let sources = "discovered_at >= $1 AND (discovered_source IN ('event', 'nip66') \
                       OR discovered_source LIKE 'directory:%')";
        let found = self
            .discovery_read(queue, |pg| async move {
                pg.query(
                    &format!(
                        "SELECT url FROM candidate WHERE {sources} UNION ALL SELECT url FROM relay WHERE {sources}"
                    ),
                    &[&at],
                )
                .await
                .map_err(pg_error(step))
            })
            .await?;
        found.iter().map(|r| get(r, 0, step)).collect()
    }

    /// The position of the job `name`; `None` before its first pass. A checkpoint of another form is none: the source is
    /// read from its first day again, which writes no URL twice.
    pub async fn discovery_position(
        &self,
        queue: Option<&Queue>,
        name: &str,
    ) -> Result<Option<Position>, Error> {
        let found = self
            .discovery_read(queue, |pg| async move { job::position(pg, name).await })
            .await?;
        Ok(found.and_then(|v| serde_json::from_value(v).ok()))
    }

    /// The relays whose `read` checks of the census were answered since `since`, the most answered first.
    pub async fn most_answered(&self, since: SystemTime) -> Result<Vec<RelayId>, Error> {
        let since_ms = bigbrotr_core::unix_ms(since);
        let found: Vec<u32> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay FROM checks WHERE type = 'read' AND status = 'ok' AND method < {COLLECT_METHOD} \
                   AND at >= fromUnixTimestamp64Milli({since_ms}) GROUP BY relay ORDER BY uniq(round) DESC, relay"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the most answered relays"))?;
        Ok(found.into_iter().map(RelayId).collect())
    }

    /// The right to write what a pass found; `None` while another pass has it.
    pub async fn discovery(&self) -> Result<Option<Queue>, Error> {
        Ok(JobLock::try_take(self, Key::DISCOVER)
            .await?
            .map(|lock| Queue { lock }))
    }
}

/// The kind of the bulk ids of discovery: a read of a whole insert day ends when a `migrate` is announced.
const KIND: &str = "discover";

/// The queue of candidates, open for one pass at a time (`Store::discovery`).
#[must_use = "the lock of discovery is released when it drops"]
pub struct Queue {
    lock: JobLock,
}

impl Queue {
    /// Writes one part of a pass at `at`, in one transaction: the mention of each URL of `known`, then the candidates
    /// `new`, but those that another writer entered meanwhile (`relay add`, `relay block`, the seed list). A mention
    /// moves `last_mentioned_at` and nothing else, but for an `expired` candidate past the time that its last attempt
    /// set: it is `waiting` again, due at once (docs/spec/census.md#validation).
    pub async fn enter(
        &mut self,
        known: &[&str],
        new: &[Candidate],
        at: SystemTime,
    ) -> Result<Entered, Error> {
        let step = "write the discovered URLs";
        let tx = self.lock.pg.transaction().await.map_err(pg_error(step))?;
        // The judgements of a round write the relay rows in id order: this one takes them in the same order.
        tx.execute(
            "UPDATE relay SET last_mentioned_at = greatest(last_mentioned_at, $2) \
             WHERE id IN (SELECT id FROM relay WHERE url = ANY($1) ORDER BY id FOR UPDATE)",
            &[&known, &at],
        )
        .await
        .map_err(pg_error(step))?;
        let again = tx
            .query_one(
                "WITH hit AS (SELECT url, status = 'expired' AND coalesce(next_attempt_at <= $2, true) AS again \
                   FROM candidate WHERE url = ANY($1) ORDER BY url FOR UPDATE), \
                 up AS (UPDATE candidate AS c SET last_mentioned_at = greatest(c.last_mentioned_at, $2), \
                   status = CASE WHEN hit.again THEN 'waiting' ELSE c.status END, \
                   next_attempt_at = CASE WHEN hit.again THEN $2 ELSE c.next_attempt_at END \
                   FROM hit WHERE c.url = hit.url RETURNING hit.again) \
                 SELECT count(*) FILTER (WHERE again) FROM up",
                &[&known, &at],
            )
            .await
            .map_err(pg_error(step))?;
        let again: i64 = get(&again, 0, step)?;
        let urls: Vec<&str> = new.iter().map(|c| c.url.as_str()).collect();
        rows::lock_all(&tx, &urls).await?;
        let new = rows::insert_new(&tx, new).await?;
        tx.commit().await.map_err(pg_error(step))?;
        Ok(Entered {
            new,
            again: u64::try_from(again).unwrap_or(0),
        })
    }

    /// Writes the position of the job `name`, `done` at `at`.
    pub async fn set_position(
        &self,
        name: &str,
        position: Position,
        at: SystemTime,
    ) -> Result<(), Error> {
        let checkpoint = serde_json::json!({ "ins": position.ins, "at_ms": position.at_ms });
        job::set_position(&self.lock.pg, name, &checkpoint, at).await
    }

    /// Ends the pass: the next one can start at once.
    pub async fn close(self) -> Result<(), Error> {
        self.lock.release("end a discovery pass").await
    }
}

/// The row of `url` as discovery enters it at `at`: `waiting`, due at once.
pub fn candidate(url: RelayUrl, source: &str, from: Option<EventId>, at: SystemTime) -> Candidate {
    Candidate {
        url,
        discovered_at: at,
        discovered_source: source.to_owned(),
        discovered_from: from.map(|id| id.0),
        last_mentioned_at: at,
        attempts: 0,
        next_attempt_at: Some(at),
        last_reason: None,
        status: crate::pg::rows::candidate::Status::Waiting,
    }
}
