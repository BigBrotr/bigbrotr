//! The doors of discovery (docs/spec/census.md#sources): the URLs that the events name which arrived since a pass, the
//! rows of a URL in the registry and the queue of candidates, the positions of a pass in `job`, and the relays that
//! the census listens to when no event with URLs is stored. `census::discover` decides what becomes a candidate.
//!
//! One pass writes at a time in an installation, the census or `bigbrotr relay discover`: a `Queue` is the job lock
//! `discover`, and every write runs on the session of that lock, so a pass that lost it writes nothing more. Two passes
//! beside each other would each count the cap of a host for themselves.

mod cut;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{DISCOVERY, FailedWhy};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, RelayId};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};

pub use self::cut::{Cut, Place};
use crate::client::Query;
use crate::locator::Look;
use crate::ops::doctor::Day;
use crate::pg::Again;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::candidate::Candidate;
use crate::pg::rows::job::Failure;
use crate::pg::rows::marked_day::Locator;
use crate::pg::rows::{batch, get, job, open_epoch, registry as rows};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error, pg_error};

/// At most this many URLs of one event are read, the first ones (start value, docs/spec/census.md#sources).
pub const EVENT_URLS: usize = 100;
/// At most this many URL texts of one read (start value, docs/spec/census.md#sources): the memory of a pass has a bound
/// whatever a stranger writes. A read that holds more gives none (`TooMany`).
pub const READ_URLS: usize = 50_000;
/// The bytes of these texts at most (start value): `READ_URLS` texts of a usual length take 2 MB, of the longest one
/// hundreds.
pub const READ_BYTES: usize = 16 << 20;
/// The events of one read, about at most (start value, docs/spec/census.md#read-cut): its memory grows with them, 150
/// MiB for so many contact lists, and a statement of a job has 256 MiB in the smallest installation.
pub const READ_EVENTS: u64 = 250_000;
/// A URL text is cut here, past the longest URL of the rules: the cut text is refused as too long.
const TEXT_CHARS: usize = 2 * bigbrotr_core::url::MAX_CHARS;
/// The events over `EVENT_URLS` of one read are named up to this many.
const CAPPED: usize = 10_000;
const DAY_MS: i64 = 86_400_000;

/// The URLs that a source of stored events holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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
    fn kinds(self) -> &'static str {
        match self {
            Events::RelayLists => "kind = 10002",
            Events::Contacts => "kind = 3",
            Events::Monitors => "kind = 30166",
            Events::Links => "kind NOT IN (10002, 30166)",
        }
    }

    /// Whether `kind` is one of `kinds`.
    fn has(self, kind: u16) -> bool {
        match self {
            Events::RelayLists => kind == 10_002,
            Events::Contacts => kind == 3,
            Events::Monitors => kind == 30_166,
            Events::Links => !matches!(kind, 10_002 | 30_166),
        }
    }

    /// The levels that hold the URLs of the source. A `meta` row has no tag with a URL, and only a `full` one has content.
    fn levels(self) -> &'static str {
        match self {
            Events::RelayLists | Events::Monitors | Events::Links => "level != 'meta'",
            Events::Contacts => "level = 'full'",
        }
    }

    /// The rows of the source.
    fn rows(self) -> String {
        format!("{} AND {}", self.kinds(), self.levels())
    }

    /// The word of `discovered_source` for a URL of the source.
    pub fn word(self) -> &'static str {
        match self {
            Events::RelayLists | Events::Contacts | Events::Links => "event",
            Events::Monitors => "nip66",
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

/// A URL text with its first event; `events`, `urls`, `capped`, `found` and `arrived` count only in the
/// first row (`Store::mentions_in`).
#[derive(clickhouse::Row, Deserialize)]
struct MentionRow {
    text: String,
    from: [u8; 32],
    events: u64,
    urls: u64,
    capped: Vec<[u8; 32]>,
    found: u64,
    arrived: u64,
}

/// A read of `Store::mentions` that holds more than `READ_URLS` texts or `READ_BYTES` of them. Which ones a cut answer
/// would leave out is for a stranger to decide, so none counts, and smaller reads take them all.
#[derive(Debug)]
pub struct TooMany {
    /// The URLs of the read, at most `EVENT_URLS` of each event.
    pub urls: u64,
}

/// The answer of `Store::mentions`.
pub struct Mentions {
    /// The events of the read.
    pub events: u64,
    /// The URLs that count: at most `EVENT_URLS` of each event.
    pub urls: u64,
    /// The events with more than `EVENT_URLS` URLs, the first `CAPPED`.
    pub capped: Vec<EventId>,
    /// The URL texts, the ones that the most events name first.
    pub texts: Vec<Mention>,
}

const MENTIONS: &str = "read the URLs of the stored events";

/// The position of a source in `job`: `discover:event`, `discover:links`, `discover:directory:<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    #[serde(flatten)]
    pub read: UpTo,
    /// Of the insert day after `UpTo::Ins`, a closed one: every event up to this place, whatever cuts the next pass
    /// makes. `None`: nothing of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// What stands before the position and is not read, since the engine refused each read of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<Cut>,
    /// The time of the pass that wrote it.
    pub at_ms: i64,
}

/// What the passes of a source have read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpTo {
    /// Every event that arrived with an epoch number up to this one.
    Epoch(u64),
    /// Every insert day up to this one, read after it closed; for a directory the day of the last `GET`.
    Ins(Day),
}

/// The events that a step of a pass takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arrived {
    /// The insert days, the first and the last one: the whole days, or where the events of `epochs` are looked for first.
    pub days: (Day, Day),
    /// Every event that `by_arrival` has with a number over the first one, up to the second one, of any insert day;
    /// `None`: the whole days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epochs: Option<(u64, u64)>,
}

/// A read of what arrived after a position, with the position after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub arrived: Arrived,
    pub epoch: u64,
}

/// The answer of `Store::arrived_after`.
pub struct Arrivals {
    /// The reads that take what arrived, in order.
    pub steps: Vec<Step>,
    /// `by_arrival` before the steps, when they read it.
    look: Option<Look>,
}

/// The steps from the epoch `read` to `end`, an insert day each, so that a pass that stops goes on after the last one.
/// `days`: the insert days of the epochs from the one to the other, in order, each with its lowest number: that of `read`
/// too, since an epoch that a stop cut after it has rows of that day and no number here. An import can write a day
/// beside a later one, so the rows of a day are those of its step and of the later ones: each step takes the days up to
/// the last one. Without `is_known`, `by_arrival` cannot tell what arrived after `read`: each step is a whole day, from
/// `first` when no pass has read before.
fn steps(
    read: Option<u64>,
    end: u64,
    days: &[(Day, u64)],
    first: Option<Day>,
    is_known: bool,
) -> Vec<Step> {
    let (Some(&(from, _)), Some(&(last, _))) = (days.first(), days.last()) else {
        return Vec::new();
    };
    // Every number below that of a later day is read with this one.
    let up_to = |day: Day| {
        let later = days
            .iter()
            .filter(|(d, _)| *d > day)
            .map(|(_, low)| low.saturating_sub(1));
        later.min().unwrap_or(end)
    };
    if !is_known {
        let days = first.unwrap_or(from).min(from)..=last;
        return days
            .map(|day| Step {
                arrived: Arrived {
                    days: (day, day),
                    epochs: None,
                },
                epoch: up_to(day).max(read.unwrap_or(0)),
            })
            .collect();
    }
    let mut after = read.unwrap_or(0);
    let mut steps = Vec::new();
    for (day, _) in days {
        let epoch = up_to(*day);
        if epoch > after {
            steps.push(Step {
                arrived: Arrived {
                    days: (from, last),
                    epochs: Some((after, epoch)),
                },
                epoch,
            });
            after = epoch;
        }
    }
    steps
}

/// What `Queue::enter` wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entered {
    /// The new candidates.
    pub new: u64,
    /// The expired candidates that wait again.
    pub again: u64,
}

/// Whether `by_arrival` holds each row with a number over `after` at this look.
fn holds(look: &Look, after: u64) -> bool {
    let kept = look.first_kept().is_none_or(|first| after + 1 >= first);
    kept && look.complete().is_ok()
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

    /// What arrived for `sources` after the epoch `read` and is acknowledged, in the reads that take it; none when nothing
    /// did. With no `read` it is every stored event of them. It reads `by_arrival` for it, and whole insert days where
    /// that table does not go back so far, or lacks rows as its rebuild runs (docs/spec/data.md#locators).
    pub async fn arrived_after(
        &self,
        queue: Option<&Queue>,
        sources: &[Events],
        read: Option<u64>,
    ) -> Result<Arrivals, Error> {
        let none = || Arrivals {
            steps: Vec::new(),
            look: None,
        };
        let after = read.unwrap_or(0);
        let (end, days, look) = self
            .discovery_read(queue, |pg| async move {
                let Some(end) = open_epoch::end_of_walk(pg)
                    .await?
                    .filter(|end| *end > after)
                else {
                    return Ok((0, Vec::new(), None));
                };
                let days = batch::days_between(pg, after, end).await?;
                Ok((end, days, Some(Look::take(pg, Locator::ByArrival).await?)))
            })
            .await?;
        let Some(look) = look else {
            return Ok(none());
        };
        let is_known = read.is_some() && holds(&look, after);
        let first = match read {
            Some(_) => None,
            None => match self.first_day(sources).await? {
                Some(first) => Some(first),
                None => return Ok(none()),
            },
        };
        Ok(Arrivals {
            steps: steps(read, end, &days, first, is_known),
            look: is_known.then_some(look),
        })
    }

    /// How `cut`, which an earlier pass left, is read now: by number while `by_arrival` holds what arrived in it, else by
    /// whole insert days (`Cut::of_every_day`). After the read `took_all` of the other value says whether it did.
    pub async fn left_now(
        &self,
        queue: Option<&Queue>,
        cut: Cut,
    ) -> Result<(Cut, Arrivals), Error> {
        let mut look = None;
        if let Some((after, _)) = cut.arrived.epochs {
            let now = self
                .discovery_read(queue, |pg| Look::take(pg, Locator::ByArrival))
                .await?;
            look = holds(&now, after).then_some(now);
        }
        let now = match look {
            Some(_) => cut,
            None => cut.of_every_day(),
        };
        let arrivals = Arrivals {
            steps: Vec::new(),
            look,
        };
        Ok((now, arrivals))
    }

    /// Whether the reads of `arrivals` until now took every event that arrived. `false`: a rebuild has emptied
    /// `by_arrival` since the look of `arrivals`, or a week of it went, so a read beside it can lack rows, and no position
    /// may pass them (`Look::proves_miss`).
    pub async fn took_all(
        &self,
        queue: Option<&Queue>,
        arrivals: &Arrivals,
    ) -> Result<bool, Error> {
        let Some(look) = &arrivals.look else {
            return Ok(true);
        };
        let later = self
            .discovery_read(queue, |pg| Look::take(pg, look.locator))
            .await?;
        Ok(look.proves_miss(&later).is_ok())
    }

    /// The URLs that the events of `cut` name, by arrival and never by `created_at`, so an old event that arrived today
    /// is read today. Each text comes once, the ones that the most events name first, as the cap of a host takes the
    /// first ones. The statement has ended when they are here: the engine waits 30 s for a client that reads slowly,
    /// and what a pass does with a text can take longer.
    ///
    /// The insert days of what arrived bound the read. They are those of the epochs, and some bodies have an older one: a
    /// richer body keeps the first insert day of its id (docs/spec/data.md#events), and a cut epoch that collect completes
    /// later has no `batch` row. So a read that found fewer events than arrived runs again over every day.
    pub async fn mentions(&self, cut: &Cut) -> Result<Result<Mentions, TooMany>, Error> {
        let (mentions, found_all) = self.mentions_in(cut, true).await?;
        if found_all || mentions.is_err() {
            return Ok(mentions);
        }
        let (mentions, _) = self.mentions_in(cut, false).await?;
        Ok(mentions)
    }

    /// `mentions` of the insert days of `cut`, or of every one; with whether it found every event that arrived, at any
    /// level.
    async fn mentions_in(
        &self,
        cut: &Cut,
        of_days: bool,
    ) -> Result<(Result<Mentions, TooMany>, bool), Error> {
        let source = cut.source;
        let (levels, urls) = (source.levels(), source.urls());
        let mut wanted = vec![format!("{}{}", source.kinds(), cut.in_events())];
        if of_days {
            let (from, to) = cut.arrived.days;
            wanted.push(format!("ins BETWEEN {from} AND {to}"));
        }
        let mut arrived = format!("toUInt64({})", cut.events.unwrap_or(0));
        match cut.arrived.epochs {
            // `created_at` and the start of the id come before the tags and the content, which only the rows that
            // arrived give. With none, the engine reads no row of `events`: `created_at` is in its key.
            Some(epochs) => {
                let rows = cut.in_arrivals(epochs);
                wanted.push(format!(
                    "(created_at, substring(id, 1, 8)) IN (SELECT created_at, id8 FROM by_arrival WHERE {rows})"
                ));
                if cut.events.is_none() {
                    arrived = format!(
                        "assumeNotNull((SELECT uniqExact(reinterpretAsUInt64(id8)) FROM by_arrival WHERE {rows}))"
                    );
                }
            }
            None => wanted.push(levels.to_owned()),
        }
        let wanted = wanted.join(" AND ");
        // The copies of an event that are not merged yet hold the same tags, but a poorer one can lack them: one of the
        // levels that hold the URLs counts. Each event has one item beside its URLs, so the group of that item, the
        // first row, counts the events, those with no URL too.
        let most = READ_URLS + 2;
        let mut rows = self
            .pass_query(
                &format!(
                    "SELECT toValidUTF8(item.2) AS text, argMin(id, (created_at, id)) AS from, countIf(holds) AS events, \
                       sum(least(n, {EVENT_URLS})) AS urls, \
                       groupArrayIf({CAPPED})(id, item.1 AND n > {EVENT_URLS}) AS capped, \
                       uniqExactIf(reinterpretAsUInt64(substring(id, 1, 8)), item.1) AS found, {arrived} AS arrived \
                     FROM (SELECT id, created_at, holds, length(named) AS n, \
                             arrayJoin(arrayConcat([(true, '')], \
                               arrayMap(v -> (false, substringUTF8(v, 1, {TEXT_CHARS})), arraySlice(named, 1, {EVENT_URLS})) \
                             )) AS item \
                           FROM (SELECT id, created_at, {levels} AS holds, if(holds, {urls}, []) AS named \
                                 FROM events WHERE {wanted} LIMIT 1 BY id, holds)) \
                     GROUP BY item ORDER BY item.1 DESC, events DESC, item.2 LIMIT {most}"
                ),
            )
            .await?
            .fetch::<MentionRow>();
        let counts = rows.next().await.map_err(ch_error(MENTIONS))?;
        // With no row there is no count of what arrived, and a cut of what arrived is never empty.
        let found_all = match &counts {
            Some(counts) => counts.found >= counts.arrived,
            None => cut.arrived.epochs.is_none(),
        };
        let (events, urls, capped) =
            counts.map_or((0, 0, Vec::new()), |c| (c.events, c.urls, c.capped));
        let mut texts = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next().await.map_err(ch_error(MENTIONS))? {
            bytes += row.text.len();
            if texts.len() == READ_URLS || bytes > READ_BYTES {
                return Ok((Err(TooMany { urls }), found_all));
            }
            texts.push(Mention {
                text: row.text,
                from: Some(EventId(row.from)),
            });
        }
        let mentions = Mentions {
            events,
            urls,
            capped: capped.into_iter().map(EventId).collect(),
            texts,
        };
        Ok((Ok(mentions), found_all))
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

    /// How many URLs of each host discovery entered from `at` on that are still a candidate or a relay by now, for the cap
    /// of a host, by the `mark` of the host: the `most` hosts with the most URLs. A URL of the seed list or of the user
    /// counts in no cap. No index holds the time of discovery, so this reads both tables whole.
    pub async fn discovered_since(
        &self,
        queue: Option<&Queue>,
        at: SystemTime,
        most: usize,
        mark: fn(&str) -> u64,
    ) -> Result<HashMap<u64, u32>, Error> {
        let step = "count the URLs discovered today by host";
        // The host of a canonical URL: a name, an IPv4 address, or an IPv6 address in its brackets. A row of another form
        // counts for no host.
        let host = r"substring(url from '^wss?://(\[[^]]*\]|[^:/]+)')";
        let sources = "discovered_at >= $1 AND (discovered_source IN ('event', 'nip66') \
                       OR discovered_source LIKE 'directory:%')";
        let sql = format!(
            "SELECT host, count(*) FROM (SELECT {host} AS host FROM candidate WHERE {sources} \
               UNION ALL SELECT {host} FROM relay WHERE {sources}) AS entered \
             WHERE host IS NOT NULL GROUP BY host ORDER BY count(*) DESC LIMIT {most}"
        );
        let sql = sql.as_str();
        self.discovery_read(queue, |pg| async move {
            // A row at a time: the names of the hosts of a day have no bound, their marks have one.
            let rows = pg.query_raw(sql, [at]).await.map_err(pg_error(step))?;
            let mut rows = std::pin::pin!(rows);
            let mut hosts = HashMap::new();
            while let Some(row) = rows.try_next().await.map_err(pg_error(step))? {
                let (host, urls): (String, i64) = (get(&row, 0, step)?, get(&row, 1, step)?);
                hosts.insert(mark(&host), u32::try_from(urls).unwrap_or(u32::MAX));
            }
            Ok(hosts)
        })
        .await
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

/// The key of a failure of discovery in its position, as each statistics table has one for each of its pieces.
const PIECE: &str = "pass";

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
    /// moves `last_mentioned_at` once a UTC day and nothing else, but for two rows: a relay with an alias test after its
    /// last mention, as the next test asks whether one came since (docs/spec/census.md#alias-retest), and an `expired`
    /// candidate past the time that its last attempt set: it is `waiting` again, due at once
    /// (docs/spec/census.md#validation).
    pub async fn enter(
        &mut self,
        known: &[&str],
        new: &[Candidate],
        at: SystemTime,
    ) -> Result<Entered, Error> {
        let step = "write the discovered URLs";
        let day_ms = bigbrotr_core::unix_ms(at).div_euclid(DAY_MS) * DAY_MS;
        let day = UNIX_EPOCH + Duration::from_millis(u64::try_from(day_ms).unwrap_or(0));
        let tx = self.lock.pg.transaction().await.map_err(pg_error(step))?;
        // The judgements of a round write the relay rows in id order: this one takes them in the same order.
        tx.execute(
            "UPDATE relay SET last_mentioned_at = $2 WHERE id IN \
               (SELECT id FROM relay WHERE url = ANY($1) \
                  AND (coalesce(last_mentioned_at < $3, true) OR last_mentioned_at <= alias_at) ORDER BY id FOR UPDATE)",
            &[&known, &at, &day],
        )
        .await
        .map_err(pg_error(step))?;
        let again = tx
            .query_one(
                "WITH hit AS (SELECT url, status = 'expired' AND coalesce(next_attempt_at <= $2, true) AS again \
                   FROM candidate WHERE url = ANY($1) \
                     AND (last_mentioned_at < $3 OR status = 'expired' AND coalesce(next_attempt_at <= $2, true)) \
                   ORDER BY url FOR UPDATE), \
                 up AS (UPDATE candidate AS c SET last_mentioned_at = greatest(c.last_mentioned_at, $2), \
                   status = CASE WHEN hit.again THEN 'waiting' ELSE c.status END, \
                   next_attempt_at = CASE WHEN hit.again THEN $2 ELSE c.next_attempt_at END \
                   FROM hit WHERE c.url = hit.url RETURNING hit.again) \
                 SELECT count(*) FILTER (WHERE again) FROM up",
                &[&known, &at, &day],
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
        let checkpoint = serde_json::to_value(position).unwrap_or_default();
        job::set_position(&self.lock.pg, name, &checkpoint, at).await
    }

    /// Writes how the pass that ends at `now_ms` went, where every role reads what failed
    /// (docs/spec/statistics.md#failed): why it did not read some events, and when the next pass tries them; `None`: it
    /// left nothing, and after such a pass this writes nothing.
    pub async fn outcome(
        &self,
        failed: Option<(FailedWhy, String)>,
        now_ms: i64,
        next_ms: i64,
    ) -> Result<(), Error> {
        let name = format!("{}{DISCOVERY}", job::FAILED);
        let last = job::position(&self.lock.pg, &name).await?;
        let last: BTreeMap<String, Failure> = last
            .and_then(|last| serde_json::from_value(last).ok())
            .unwrap_or_default();
        if failed.is_none() && last.is_empty() {
            return Ok(());
        }
        let after = |why| Failure {
            next_ms: Some(next_ms),
            ..Failure::after(last.get(PIECE), now_ms, why)
        };
        let now = failed.map(|why| (PIECE, after(why)));
        let now: BTreeMap<&str, Failure> = now.into_iter().collect();
        let now = serde_json::to_value(now).unwrap_or_default();
        let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(now_ms).unwrap_or(0));
        job::set_position(&self.lock.pg, &name, &now, at).await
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

#[cfg(test)]
mod tests {
    use super::*;

    // Property (`store::a_position_is_read_back`): a checkpoint of the form with no place, as every installation has
    // it, is the end of a day, and one with a place in a day and with what is left is read back whole. Source of truth:
    // the texts written here.
    #[test]
    fn a_position_is_read_back() {
        let read = |text: &str| -> Position { serde_json::from_str(text).unwrap() };
        let day = |read, place, left| Position {
            read,
            place,
            left,
            at_ms: 5,
        };
        let (ins, epoch) = (UpTo::Ins(20_815), UpTo::Epoch(9));
        assert_eq!(read(r#"{"ins":20815,"at_ms":5}"#), day(ins, None, vec![]));
        assert_eq!(read(r#"{"epoch":9,"at_ms":5}"#), day(epoch, None, vec![]));
        let place = Place {
            kind: 1_066,
            author: [0x9b; 32],
            created_at: u64::MAX,
            id: [0xff; 32],
        };
        let arrived = Arrived {
            days: (20_815, 20_816),
            epochs: Some((7, 9)),
        };
        let left = Cut {
            to: Some(place),
            ..Cut::all(Events::RelayLists, arrived)
        };
        let whole = day(ins, Some(place), vec![left, left.of_every_day()]);
        let text = serde_json::to_string(&whole).unwrap();
        assert_eq!(read(&text), whole);
        let (author, id) = ("9b".repeat(32), "ff".repeat(32));
        let at = format!(
            r#""place":{{"kind":1066,"author":"{author}","created_at":18446744073709551615,"id":"{id}"}}"#
        );
        assert!(text.contains(&at), "{text}");
    }
}
