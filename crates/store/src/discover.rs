//! The doors of discovery (docs/spec/census.md#sources): the URLs that the events name which arrived since a pass, the
//! rows of a URL in the registry and the queue of candidates, the positions of a pass in `job`, and the relays that
//! the census listens to when no event with URLs is stored. `census::discover` decides what becomes a candidate.
//!
//! One pass writes at a time in an installation, the census or `bigbrotr relay discover`: a `Queue` is the job lock
//! `discover`, and every write runs on the session of that lock, so a pass that lost it writes nothing more. Two passes
//! beside each other would each count the cap of a host for themselves.

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, RelayId};
use serde::{Deserialize, Serialize};

use crate::client::Query;
use crate::locator::Look;
use crate::ops::doctor::Day;
use crate::pg::Again;
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::candidate::Candidate;
use crate::pg::rows::marked_day::Locator;
use crate::pg::rows::{batch, get, job, open_epoch, registry as rows};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error, pg_error};

/// At most this many URLs of one event are read, the first ones (start value, docs/spec/census.md#sources).
pub const EVENT_URLS: usize = 100;
/// At most this many URL texts of one read, those that the most events name first (start value,
/// docs/spec/census.md#sources): the memory of a pass has a bound whatever a spammer writes, and a relay that many
/// events name comes before a URL of one event.
pub const READ_URLS: usize = 50_000;
/// The bytes of these texts at most (start value): `READ_URLS` texts of a usual length take 2 MB, of the longest one
/// hundreds.
pub const READ_BYTES: usize = 16 << 20;
/// The events of one read, about at most (start value, docs/spec/census.md#sources): its memory grows with them, 150 MiB
/// for so many contact lists, and a statement of a job has 256 MiB in the smallest installation.
pub const READ_EVENTS: u64 = 250_000;
/// A URL text is cut here, past the longest URL of the rules: the cut text is refused as too long.
const TEXT_CHARS: usize = 2 * bigbrotr_core::url::MAX_CHARS;
/// The events over `EVENT_URLS` of one read are named up to this many.
const CAPPED: usize = 10_000;
const DAY_MS: i64 = 86_400_000;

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
    fn kinds(self) -> &'static str {
        match self {
            Events::RelayLists => "kind = 10002",
            Events::Contacts => "kind = 3",
            Events::Monitors => "kind = 30166",
            Events::Links => "kind NOT IN (10002, 30166)",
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

    /// The rows of `by_arrival` of the source with a number over `after`, up to `to`.
    fn arrival_rows(self, after: u64, to: u64) -> String {
        format!("epoch > {after} AND epoch <= {to} AND {}", self.kinds())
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

/// A URL text with its first event; `events`, `urls`, `capped` and `found` count only in the first row
/// (`Store::mentions_in`).
#[derive(clickhouse::Row, Deserialize)]
struct MentionRow {
    text: String,
    from: [u8; 32],
    events: u64,
    urls: u64,
    capped: Vec<[u8; 32]>,
    found: u64,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    #[serde(flatten)]
    pub read: UpTo,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrived {
    /// The insert days, the first and the last one: the whole days, or where the events of `epochs` are looked for first.
    pub days: (Day, Day),
    /// Every event that `by_arrival` has with a number over the first one, up to the second one, of any insert day;
    /// `None`: the whole days.
    pub epochs: Option<(u64, u64)>,
}

/// One read of `Store::mentions`: the events of a source in an `Arrived`, of the kinds `kinds` and of the authors whose
/// first byte is one of `authors`, each the first and the last one. The key of `events` is the kind and then the author,
/// so a read of several kinds takes every author: with a part of them it would open every one of its kinds in every part
/// of the table, and so would each read after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub source: Events,
    /// `None`: every kind of the source, which has one alone.
    pub kinds: Option<(u16, u16)>,
    pub authors: (u8, u8),
    /// The events that arrived; of whole days the rows, so an event with two copies counts twice.
    pub events: u64,
}

impl Cut {
    /// The condition on the kind, after another one.
    fn kinds_in(&self) -> String {
        match self.kinds {
            None => String::new(),
            Some((first, last)) if first == last => format!(" AND kind = {first}"),
            Some((first, last)) => format!(" AND kind BETWEEN {first} AND {last}"),
        }
    }

    /// The condition on the author in `column`, after another one.
    fn authors_in(&self, column: &str) -> String {
        let (first, last) = self.authors;
        let from = (first > 0).then(|| format!(" AND {column} >= unhex('{first:02x}')"));
        let end = last.checked_add(1);
        let to = end.map(|end| format!(" AND {column} < unhex('{end:02x}')"));
        from.into_iter().chain(to).collect()
    }
}

/// The events that arrived for each source, of the authors with one first byte.
#[derive(clickhouse::Row, Deserialize)]
struct Counted {
    author: u8,
    events: Vec<u64>,
}

/// The events of a source on whole insert days, of one kind.
#[derive(clickhouse::Row, Deserialize)]
struct OfKind {
    kind: u16,
    events: u64,
}

/// The events of a source on whole insert days, of one kind and of the authors with one first byte.
#[derive(clickhouse::Row, Deserialize)]
struct OfAuthors {
    kind: u16,
    author: u8,
    events: u64,
}

/// The reads of `source` in the order of the key of `events`: kinds that follow each other share one of about `most`
/// events, and a kind with more has its own, by the first byte of the author. `kinds`: the events of each kind, in order;
/// `authors`: those of each kind over `most`.
fn cuts_by_kind(source: Events, kinds: &[OfKind], authors: &[OfAuthors], most: u64) -> Vec<Cut> {
    let mut cuts: Vec<Cut> = Vec::new();
    // The last cut takes more kinds.
    let mut open = false;
    for of in kinds {
        if of.events > most {
            let mine = authors.iter().filter(|a| a.kind == of.kind);
            let mine = mine.map(|a| (a.author, a.events));
            cuts.extend(cuts_by_author(source, Some((of.kind, of.kind)), mine, most));
            open = false;
            continue;
        }
        match cuts.last_mut() {
            Some(Cut {
                kinds: Some((_, last)),
                events,
                ..
            }) if open && *events + of.events <= most => {
                *last = of.kind;
                *events += of.events;
            }
            _ => cuts.push(Cut {
                source,
                kinds: Some((of.kind, of.kind)),
                authors: (0, u8::MAX),
                events: of.events,
            }),
        }
        open = true;
    }
    cuts
}

/// The reads of the kinds `kinds` of `source`, in the order of the authors: about `most` events in each, or those of one
/// first byte that has more. `counts`: the events of each first byte, in order.
fn cuts_by_author(
    source: Events,
    kinds: Option<(u16, u16)>,
    counts: impl Iterator<Item = (u8, u64)>,
    most: u64,
) -> Vec<Cut> {
    let mut cuts: Vec<Cut> = Vec::new();
    for (byte, events) in counts.filter(|(_, events)| *events > 0) {
        let first = match cuts.last_mut() {
            Some(cut) if cut.events + events <= most => {
                cut.events += events;
                continue;
            }
            Some(cut) => {
                cut.authors.1 = byte - 1;
                byte
            }
            None => 0,
        };
        cuts.push(Cut {
            source,
            kinds,
            authors: (first, u8::MAX),
            events,
        });
    }
    cuts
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
        let is_known = read.is_some()
            && look.complete().is_ok()
            && look.first_kept().is_none_or(|first| after + 1 >= first);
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

    /// Whether the reads of `arrivals` until now took every event that arrived. `false`: a rebuild has emptied
    /// `by_arrival` since `arrived_after`, or a week of it went, so a read beside it can lack rows, and no position may
    /// pass them (`Look::proves_miss`).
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

    /// The reads that take what `arrived` for `sources`, of about `most` events each: none for a source that got nothing.
    /// One read of `by_arrival` counts the events of all of them; whole days are counted in `events` (`whole_days`).
    pub async fn arrived_of(
        &self,
        sources: &[Events],
        arrived: Arrived,
        most: u64,
    ) -> Result<Vec<Cut>, Error> {
        let each = |form: &dyn Fn(Events) -> String, by: &str| -> String {
            let of: Vec<String> = sources.iter().map(|&source| form(source)).collect();
            of.join(by)
        };
        let Some((after, to)) = arrived.epochs else {
            let mut cuts = Vec::new();
            for &source in sources {
                cuts.append(&mut self.whole_days(source, arrived.days, most).await?);
            }
            return Ok(cuts);
        };
        let sql = format!(
            "SELECT reinterpretAsUInt8(substring(pk4, 1, 1)) AS author, [{}] AS events FROM by_arrival \
             WHERE epoch > {after} AND epoch <= {to} AND ({}) GROUP BY author ORDER BY author",
            each(
                &|s| format!("uniqExactIf(reinterpretAsUInt64(id8), {})", s.kinds()),
                ", "
            ),
            each(&|s| s.kinds().to_owned(), " OR ")
        );
        let counts: Vec<Counted> = self
            .pass_query(&sql)
            .await?
            .fetch_all()
            .await
            .map_err(ch_error("count the events that arrived"))?;
        let of = |(i, &source): (usize, &Events)| {
            let counts = counts
                .iter()
                .map(move |c| (c.author, c.events.get(i).copied().unwrap_or(0)));
            cuts_by_author(source, None, counts, most)
        };
        Ok(sources.iter().enumerate().flat_map(of).collect())
    }

    /// The reads that take the events of `source` on the whole insert days `days`, of about `most` events each. The authors
    /// are counted for the kinds that need more than one read alone, so an answer has at most one row for each kind.
    async fn whole_days(
        &self,
        source: Events,
        (from, to): (Day, Day),
        most: u64,
    ) -> Result<Vec<Cut>, Error> {
        let at = "count the events of whole days";
        let rows = format!("ins BETWEEN {from} AND {to} AND {}", source.rows());
        let kinds: Vec<OfKind> = self
            .pass_query(&format!(
                "SELECT kind, count() AS events FROM events WHERE {rows} GROUP BY kind ORDER BY kind"
            ))
            .await?
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        let large = kinds.iter().filter(|of| of.events > most);
        let large: Vec<String> = large.map(|of| of.kind.to_string()).collect();
        let mut authors: Vec<OfAuthors> = Vec::new();
        if !large.is_empty() {
            authors = self
                .pass_query(&format!(
                    "SELECT kind, reinterpretAsUInt8(substring(pubkey, 1, 1)) AS author, count() AS events FROM events \
                     WHERE {rows} AND kind IN ({}) GROUP BY kind, author ORDER BY kind, author",
                    large.join(", ")
                ))
                .await?
                .fetch_all()
                .await
                .map_err(ch_error(at))?;
        }
        Ok(cuts_by_kind(source, &kinds, &authors, most))
    }

    /// The URLs that the events of `cut` in `arrived` name, by arrival and never by `created_at`, so an old event that
    /// arrived today is read today. Each text comes once, the ones that the most events name first: at most `READ_URLS`
    /// of them and `READ_BYTES`. The statement has ended when they are here: the engine waits 30 s for a client that
    /// reads slowly, and what a pass does with a text can take longer.
    ///
    /// The insert days of what arrived bound the read. They are those of the epochs, and some bodies have an older one: a
    /// richer body keeps the first insert day of its id (docs/spec/data.md#events), and a cut epoch that collect completes
    /// later has no `batch` row. So a read that found fewer events than arrived runs again over every day.
    pub async fn mentions(&self, arrived: Arrived, cut: &Cut) -> Result<Mentions, Error> {
        let (mentions, found) = self
            .mentions_in(cut, Some(arrived.days), arrived.epochs)
            .await?;
        if arrived.epochs.is_none() || found >= cut.events {
            return Ok(mentions);
        }
        let (mentions, _) = self.mentions_in(cut, None, arrived.epochs).await?;
        Ok(mentions)
    }

    /// `mentions` of the insert days `days`, all of them with `None`, and of `epochs`, as in `Arrived`; with how many of
    /// the events that arrived it found, at any level.
    async fn mentions_in(
        &self,
        cut: &Cut,
        days: Option<(Day, Day)>,
        epochs: Option<(u64, u64)>,
    ) -> Result<(Mentions, u64), Error> {
        let source = cut.source;
        let (levels, urls) = (source.levels(), source.urls());
        let mut wanted = vec![format!(
            "{}{}{}",
            source.kinds(),
            cut.kinds_in(),
            cut.authors_in("pubkey")
        )];
        if let Some((from, to)) = days {
            wanted.push(format!("ins BETWEEN {from} AND {to}"));
        }
        match epochs {
            // `created_at` and the start of the id come before the tags and the content, which only the rows that
            // arrived give. With none, the engine reads no row of `events`: `created_at` is in its key.
            Some((after, to)) => wanted.push(format!(
                "(created_at, substring(id, 1, 8)) IN (SELECT created_at, id8 FROM by_arrival WHERE {}{})",
                source.arrival_rows(after, to),
                cut.authors_in("pk4")
            )),
            None => wanted.push(levels.to_owned()),
        }
        let wanted = wanted.join(" AND ");
        // The copies of an event that are not merged yet hold the same tags, but a poorer one can lack them: one of the
        // levels that hold the URLs counts. Each event has one item beside its URLs, so the group of that item, the
        // first row, counts the events, those with no URL too.
        let most = READ_URLS + 1;
        let mut rows = self
            .pass_query(
                &format!(
                    "SELECT toValidUTF8(item.2) AS text, argMin(id, (created_at, id)) AS from, countIf(holds) AS events, \
                       sum(least(n, {EVENT_URLS})) AS urls, \
                       groupArrayIf({CAPPED})(id, item.1 AND n > {EVENT_URLS}) AS capped, \
                       uniqExactIf(reinterpretAsUInt64(substring(id, 1, 8)), item.1) AS found \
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
        let (events, urls, capped, found) = counts.map_or((0, 0, Vec::new(), 0), |c| {
            (c.events, c.urls, c.capped, c.found)
        });
        let mut texts = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next().await.map_err(ch_error(MENTIONS))? {
            bytes += row.text.len();
            if bytes > READ_BYTES {
                break;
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
        Ok((mentions, found))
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

    // Property (`store::cuts_take_each_author_once`): the reads of a source take each first byte of an author once, in
    // order, and none has more events than the bound but one of a single byte. With few events one read takes every
    // author, with no condition on it. Source of truth: the counts written here.
    #[test]
    fn cuts_take_each_author_once() {
        let cut = |counts: &[(u8, u64)], most| -> Vec<((u8, u8), u64)> {
            let cuts = cuts_by_author(Events::Contacts, None, counts.iter().copied(), most);
            cuts.iter().map(|c| (c.authors, c.events)).collect()
        };
        assert_eq!(cut(&[], 10), []);
        assert_eq!(cut(&[(7, 0)], 10), []);
        assert_eq!(cut(&[(7, 3), (9, 0), (200, 7)], 10), [((0, 255), 10)]);
        let counts = [(0, 6), (1, 5), (2, 40), (9, 4), (254, 6), (255, 1)];
        let of = [
            ((0, 0), 6),
            ((1, 1), 5),
            ((2, 8), 40),
            ((9, 254), 10),
            ((255, 255), 1),
        ];
        assert_eq!(cut(&counts, 10), of);
        let authors = |authors| Cut {
            source: Events::Contacts,
            kinds: None,
            authors,
            events: 1,
        };
        assert_eq!(authors((0, 255)).authors_in("pk4"), "");
        assert_eq!(
            authors((9, 254)).authors_in("pk4"),
            " AND pk4 >= unhex('09') AND pk4 < unhex('ff')"
        );
    }

    // Property (`store::cuts_follow_the_key`): the reads of whole days take each kind once and in order. Kinds that follow
    // each other share a read up to the bound, with every author; a kind over the bound has reads of its own, by first
    // byte, and no kind goes into a read before it or after it. Source of truth: the counts written here.
    #[test]
    fn cuts_follow_the_key() {
        let of = |kinds: &[(u16, u64)], authors: &[(u16, u8, u64)]| -> Vec<_> {
            let kinds: Vec<OfKind> = kinds
                .iter()
                .map(|&(kind, events)| OfKind { kind, events })
                .collect();
            let authors: Vec<OfAuthors> = authors
                .iter()
                .map(|&(kind, author, events)| OfAuthors {
                    kind,
                    author,
                    events,
                })
                .collect();
            let cuts = cuts_by_kind(Events::Links, &kinds, &authors, 10);
            cuts.iter()
                .map(|c| (c.kinds.unwrap(), c.authors, c.events))
                .collect()
        };
        assert_eq!(of(&[], &[]), []);
        let all = (0, 255);
        let kinds = [(0, 4), (1, 25), (3, 6), (5, 4), (7, 1), (9, 10), (11, 1)];
        let authors = [(1, 0, 6), (1, 9, 7), (1, 200, 12)];
        let want = [
            ((0, 0), all, 4),
            ((1, 1), (0, 8), 6),
            ((1, 1), (9, 199), 7),
            ((1, 1), (200, 255), 12),
            ((3, 5), all, 10),
            ((7, 7), all, 1),
            ((9, 9), all, 10),
            ((11, 11), all, 1),
        ];
        assert_eq!(of(&kinds, &authors), want);
        let cut = |kinds| Cut {
            source: Events::Links,
            kinds,
            authors: all,
            events: 1,
        };
        assert_eq!(cut(None).kinds_in(), "");
        assert_eq!(cut(Some((7, 7))).kinds_in(), " AND kind = 7");
        assert_eq!(cut(Some((3, 5))).kinds_in(), " AND kind BETWEEN 3 AND 5");
    }
}
