//! The reads of each path (docs/spec/api.md#read-paths, #budget). A path that reads newest first walks its range of
//! `created_at` in slices (`slice`), a batch of rows at a time, then the bodies of the batch on the key of `events`, one
//! key range per locator row, with the whole filter as an exact condition. A batch ends at a whole (`created_at`, id
//! prefix) group, and the bodies of a batch are only those of its groups, so the batches are disjoint and their pages
//! follow each other in the order of the page: (`created_at` DESC, `id` ASC).
//!
//! Every statement on the record or a locator is estimated with `EXPLAIN ESTIMATE` before it runs: a slice before it is
//! read, and every read that follows a batch before one of them is made. The estimates that are counted, one for each
//! slice and one for each read that follows a batch, add up to at most the budget; a request that needs more is refused
//! with `422 query-too-broad`, but for a walk by arrival, which ends there and keeps its rows (`arrival`). A page leaves
//! a part of its budget for the marks of its items, read last (`marks`). ClickHouse holds the same limits on each
//! statement (`max_rows_to_read`, `max_execution_time`, each with the overflow mode `throw`), and the memory of one query
//! of its user.

mod arrival;
mod marks;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{EventBody, EventItem, Marks, ProblemField, Sought, Stored};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_store::locator::Look;
use bigbrotr_store::lookup::Limit;
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde::Deserialize;

use crate::cursor::Key;
use crate::doors::USE_SQL;
use crate::filter::{Filter, coordinate_text, invalid};
use crate::slice::{Slice, Slicer};
use crate::{Budget, Estimate, Plan, Query, ReadError, TooBroad};

/// The rows of one batch of a count, and of a statement of a sorted read after the first one of its request.
const BATCH: usize = 500;
/// The most key ranges in one read of `events`: the longest page, one row more, and the row of its cursor again. They
/// keep a statement near 60 KB, under the 256 KiB of `max_query_size`.
const TERMS: usize = 502;
/// The settings of a locator read newest first, as `bb.feed` has them (migrations/clickhouse/0001_record.sql): with no
/// buffering and blocks of one granule, a read in key order stops near its last row, never reading the whole kind. The
/// profile `bb_public` has them for the user who may set none (`Walk::in_order`).
const IN_ORDER: &str = "SETTINGS read_in_order_use_buffering = 0, max_block_size = 1024";
/// The steps of `log_comment`: `query <plan> estimate` and `query <plan> read`.
const ESTIMATE: &str = "estimate";
const READ: &str = "read";
/// The most bytes of one form field of the engine (`http_max_field_value_size`, its default): the text of a statement
/// with parameters, and each parameter (docs/spec/api.md#query-core).
const FIELD_BYTES: usize = 131_072;
/// A row of `events` with its sort key.
pub(crate) trait Item: clickhouse::RowOwned + clickhouse::RowRead {
    /// The columns of the row, read from `events AS e`.
    const COLUMNS: &'static str;
    fn created_at(&self) -> u64;
    /// Lower-case hex.
    fn id(&self) -> &str;
}

/// One body as a page gives it.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(crate) struct Body {
    id: String,
    pubkey: String,
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
    content: Option<String>,
    sig: Option<String>,
    level: String,
}

impl Item for Body {
    const COLUMNS: &'static str = "lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, \
        e.created_at AS created_at, e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content, \
        if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, toString(e.level) AS level";
    fn created_at(&self) -> u64 {
        self.created_at
    }
    fn id(&self) -> &str {
        &self.id
    }
}

impl Body {
    /// The position of this body on its page.
    pub(crate) fn key(&self) -> Result<Key, ReadError> {
        Ok(Key {
            at: self.created_at,
            id: event_id(&self.id)?,
        })
    }

    /// The item of a page: `lean` has no content, `meta` neither tags nor signature
    /// (docs/spec/api.md#conventions).
    pub(crate) fn item(
        self,
        marks: Marks,
        arrived_ms: Option<i64>,
    ) -> Result<EventItem, ReadError> {
        let level = match self.level.as_str() {
            "full" => Stored::Full,
            "lean" => Stored::Lean,
            "meta" => Stored::Meta,
            other => {
                return Err(ReadError::Row {
                    view: "events",
                    detail: format!("the level {other}"),
                });
            }
        };
        Ok(EventItem {
            event: EventBody {
                id: self.id,
                pubkey: self.pubkey,
                created_at: self.created_at,
                kind: self.kind,
                tags: (level != Stored::Meta).then_some(self.tags),
                content: self.content,
                sig: self.sig,
            },
            level,
            marks,
            arrived_ms,
        })
    }
}

/// The id of a body, for a count.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(crate) struct Id {
    id: String,
    created_at: u64,
}

impl Item for Id {
    const COLUMNS: &'static str = "lower(hex(e.id)) AS id, e.created_at AS created_at";
    fn created_at(&self) -> u64 {
        self.created_at
    }
    fn id(&self) -> &str {
        &self.id
    }
}

/// A locator row: the key range of one body in `events`, and its group (`created_at`, id prefix).
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Loc {
    kind: u16,
    created_at: u64,
    /// A prefix of the pubkey, lower-case hex.
    pk: String,
    /// A prefix of the id, lower-case hex.
    idp: String,
}

/// A sighting of the relay of a filter: the key of its body.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Seen {
    created_at: u64,
    idp: String,
}

/// A stored version of a (kind, pubkey).
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Version {
    kind: u16,
    /// Lower-case hex, whole.
    pk: String,
    created_at: u64,
    /// Lower-case hex, whole.
    id: String,
    /// The insert day of the body.
    ins: u16,
    /// The first `d` tag value, `''` if none.
    d: String,
}

/// A coordinate as a key (docs/spec/data.md#current-state): kind and pubkey (lower-case hex), and `d` for an
/// addressable kind.
type Coordinates = (u16, String, Option<String>);

/// The key of an asked coordinate.
fn coordinate(c: &Coordinate) -> Coordinates {
    let d = matches!(c.kind.class(), Some(KindClass::Addressable)).then(|| c.d.clone());
    (c.kind.0, hex::encode(c.pubkey.0), d)
}

/// What a filter asks for by name and one read did not find.
#[derive(Default)]
struct Absent {
    ids: Vec<EventId>,
    /// `kind:pubkey:d`.
    coordinates: Vec<String>,
    /// The look at `id_index` before the read of the ids.
    before: Option<Look>,
}

/// The current version of a coordinate, its whole id as `idp` of its key range.
#[derive(Clone, Debug)]
struct Current {
    coordinate: Coordinates,
    body: Loc,
}

impl Version {
    fn coordinate(&self) -> Coordinates {
        let d =
            matches!(Kind(self.kind).class(), Some(KindClass::Addressable)).then(|| self.d.clone());
        (self.kind, self.pk.clone(), d)
    }

    /// The future rule: a version competes when its `created_at` is at most a day after its arrival,
    /// `min(first_seen)` of its sightings (`arrivals`, by id), or the end of its insert day when it has none.
    fn competes(&self, arrivals: &HashMap<String, i64>) -> bool {
        let arrival = arrivals
            .get(&self.id)
            .copied()
            .unwrap_or((i64::from(self.ins) + 1) * DAY_MS);
        i128::from(self.created_at) * 1000 <= i128::from(arrival) + FUTURE_MS
    }
}

/// A version whose `created_at` is more than this after its arrival does not compete (docs/spec/data.md#current-state).
const FUTURE_MS: i128 = 86_400_000;
const DAY_MS: i64 = 86_400_000;

/// The current version of each coordinate of `versions` (docs/spec/data.md#current-state): of the versions that
/// compete, the highest `created_at`, at equal `created_at` the lowest id. The same rule as the direct path of
/// `store::lookup` (the finding on #2113: one door of the store would keep one of the two).
fn current<'v>(versions: &'v [Version], arrivals: &HashMap<String, i64>) -> Vec<&'v Version> {
    let mut best: HashMap<Coordinates, &Version> = HashMap::new();
    for v in versions.iter().filter(|v| v.competes(arrivals)) {
        // ids are lower-case hex of one length: their text order is their byte order
        let wins = |b: &Version| {
            (v.created_at, std::cmp::Reverse(&v.id)) > (b.created_at, std::cmp::Reverse(&b.id))
        };
        best.entry(v.coordinate())
            .and_modify(|b| {
                if wins(b) {
                    *b = v;
                }
            })
            .or_insert(v);
    }
    best.into_values().collect()
}

/// Which bodies of the key ranges of a batch belong to it.
enum Member<'m> {
    /// The bodies whose (`created_at`, the first n bytes of the id) is a group of the batch.
    Prefix(usize),
    /// The bodies of these ids (lower-case hex), each read with the key range of its prefix.
    Ids(&'m [String]),
    /// The ids of the filter decide.
    Filter,
}

/// What a path reads newest first, for any range of `created_at` and from any position in it.
struct Source {
    /// The statement up to its range: the columns, the table, the conditions on the key.
    select: String,
    /// The columns of the order: `created_at`, then the id or its prefix.
    at: &'static str,
    id: &'static str,
    /// What follows `LIMIT n`.
    tail: String,
    /// The key holds one value before `created_at`, or starts with it: the engine reads in key order and stops at the
    /// `LIMIT`. Every other read sorts each row of its range.
    in_order: bool,
    /// The bytes of the id that a row holds.
    bytes: usize,
    /// The table that can lack the row of an event of the walk.
    locator: Option<Locator>,
}

/// What one request read for its page.
pub(crate) struct Read {
    pub(crate) items: Vec<EventItem>,
    /// `not_found` of docs/spec/api.md#res-events.
    pub(crate) not_found: Option<Vec<String>>,
    /// The position that `next` holds.
    pub(crate) next: Option<Key>,
}

/// One request on a path that reads newest first.
struct Walk<'w> {
    f: &'w Filter,
    page: Option<Key>,
    source: Source,
    /// The look at `source.locator` before the walk.
    before: Option<Look>,
}

/// Where a walk goes on: the newest second left to read (`None`: no end), and in that second the ids of a condition.
struct Start {
    at: Option<u64>,
    ids: Option<String>,
}

impl Walk<'_> {
    /// The start of the walk: after `page`, else at `until`. Where a row holds a prefix of the id, the group of the
    /// cursor's id is read again: the bodies decide which of it come after the cursor.
    fn first(&self) -> Start {
        match self.page {
            Some(k) if self.f.until.is_none_or(|until| k.at <= until) => {
                let bytes = self.source.bytes;
                let from = if bytes < k.id.0.len() { ">=" } else { ">" };
                Start {
                    at: Some(k.at),
                    ids: Some(format!("{from} {}", unhex(&k.id.0[..bytes]))),
                }
            }
            _ => Start::at(self.f.until),
        }
    }
}

impl Start {
    fn at(at: Option<u64>) -> Start {
        Start { at, ids: None }
    }

    /// Just after the rows of a group.
    fn after((at, id): &Group) -> Start {
        Start {
            at: Some(*at),
            ids: Some(format!("> unhex('{id}')")),
        }
    }
}

impl Source {
    /// The rows of `slice` from `start`, which is in it.
    fn range(&self, slice: &Slice, start: &Start) -> String {
        let (at, id) = (self.at, self.id);
        let mut sql = format!("{} AND {at} >= {}", self.select, slice.from);
        if let Some(top) = start.at {
            sql.push_str(&format!(" AND {at} <= {top}"));
            if let Some(ids) = &start.ids {
                sql.push_str(&format!(
                    " AND ({at} < {top} OR ({at} = {top} AND {id} {ids}))"
                ));
            }
        }
        sql
    }

    /// The newest `n` rows of that range.
    fn newest(&self, slice: &Slice, start: &Start, n: usize) -> String {
        format!(
            "{} ORDER BY {} DESC, {} LIMIT {n}{}",
            self.range(slice, start),
            self.at,
            self.id,
            self.tail
        )
    }
}

/// The (`created_at`, id or id prefix in lower-case hex) of a row: the order of a walk.
type Group = (u64, String);

/// The rows of one statement of a walk.
enum Batch<T> {
    Locs(Vec<Loc>),
    Seen(Vec<Seen>),
    Bodies(Vec<T>),
}

impl<T: Item> Batch<T> {
    fn groups(&self) -> Vec<Group> {
        match self {
            Batch::Locs(rows) => rows.iter().map(|l| (l.created_at, l.idp.clone())).collect(),
            Batch::Seen(rows) => rows.iter().map(|s| (s.created_at, s.idp.clone())).collect(),
            Batch::Bodies(rows) => keys(rows),
        }
    }
}

/// The reads of one request on one path, with the rows its estimates have taken from the budget.
pub(crate) struct Reads<'q> {
    q: &'q Query,
    plan: Plan,
    budget: Budget,
    /// The sum of the estimates of the reads so far.
    spent: u64,
    /// The rows of the budget that the other reads of a page leave for the marks of its items.
    kept: u64,
    /// The addresses of the relay of the filter (the relay map), read once.
    relay: Vec<u32>,
    /// What `current_versions` found, read once.
    current: Option<Vec<Current>>,
    /// The end of the time of the budget.
    deadline: Instant,
}

/// The refusal of a path that this build does not read, or of a field it cannot answer; `None` for a path it reads.
pub(crate) fn refused(plan: Plan, f: &Filter, budget: Budget) -> Option<ReadError> {
    if f.search.is_some() {
        return Some(ReadError::SearchUnavailable);
    }
    let long: Vec<ProblemField> = f
        .tags
        .iter()
        .filter(|(_, values)| param_bytes(values) > FIELD_BYTES)
        .map(|(letter, _)| {
            ProblemField::new(
                &format!("#{letter}"),
                "the values are longer together than one statement takes (128 KiB)".to_owned(),
            )
        })
        .collect();
    if !long.is_empty() {
        return Some(invalid(long));
    }
    match plan {
        Plan::Search => Some(ReadError::QueryTooBroad {
            budget: Some(budget),
            cause: TooBroad::NoPath,
            fix: fix(f),
        }),
        _ => None,
    }
}

/// The bytes of a list of one or more `values` as a parameter of the engine, `['a','b']`: a quote on each side of each
/// value, a comma or `]` after it, and a backslash before each backslash, quote, backtick, tab and line feed (the
/// escape of the `clickhouse` crate).
fn param_bytes(values: &[String]) -> usize {
    let escaped = |v: &String| {
        v.chars()
            .filter(|c| matches!(c, '\\' | '\'' | '`' | '\t' | '\n'))
            .count()
    };
    values
        .iter()
        .map(|v| v.len() + escaped(v) + 3)
        .fold(1, usize::saturating_add)
}

/// What narrows `f`, for a `422` of a page by `created_at` or of a count. Every id and every coordinate is looked up before
/// another field drops a row, so only fewer of them cost less.
fn fix(f: &Filter) -> Vec<String> {
    let mut fix = Vec::new();
    if f.ids.is_empty() && f.coordinates.is_empty() {
        if f.authors.is_empty() {
            fix.push("add authors");
        }
        if f.kinds.is_empty() {
            fix.push("add kinds");
        }
        fix.push("narrow since/until");
    }
    if f.ids.len() > 1 {
        fix.push("fewer ids");
    }
    if f.coordinates.len() > 1 {
        fix.push("fewer coordinates");
    }
    fix.push(USE_SQL);
    fix.into_iter().map(str::to_owned).collect()
}

/// What a client changes when one second of `f` does not fit: a statement over several key values costs a granule of
/// each part for each value, however short its slice, so fewer values of the fields of the key, not one more field.
fn fewer(plan: Plan, f: &Filter) -> Vec<String> {
    let mut fields = Vec::new();
    if matches!(plan, Plan::EventsKey | Plan::ByAuthor) && f.authors.len() > 1 {
        fields.push("fewer authors".to_owned());
    }
    if matches!(plan, Plan::EventsKey | Plan::ByTime) && f.kinds.len() > 1 {
        fields.push("fewer kinds".to_owned());
    }
    if let (Plan::Tags, Some((letter, values))) = (plan, f.tags.iter().next())
        && values.len() > 1
    {
        fields.push(format!("fewer #{letter} values"));
    }
    if fields.is_empty() {
        return fix(f);
    }
    fields.push(USE_SQL.to_owned());
    fields
}

impl<'q> Reads<'q> {
    pub(crate) fn new(q: &'q Query, plan: Plan, budget: Budget) -> Reads<'q> {
        Reads {
            q,
            plan,
            budget,
            spent: 0,
            kept: 0,
            relay: Vec::new(),
            current: None,
            deadline: Instant::now() + budget.max_time,
        }
    }

    /// The page of `f` after `page`, newest first; `next` is the position of its last item when a next page is there.
    pub(crate) async fn by_created_at(
        mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Read, ReadError> {
        let limit = usize::from(f.limit);
        self.keep_for_marks();
        let mut rows: Vec<Body> = Vec::new();
        if limit > 0 {
            // one row more than the page shows whether a next page is there
            self.walk(f, page, Some(limit + 1), |more| rows.extend(more))
                .await?;
        }
        let shown: HashSet<&str> = rows.iter().map(|b| b.id.as_str()).collect();
        let absent = if limit > 0 && page.is_none() && f.is_of_ids_alone() {
            // The walk read all of them, and proved each miss: an event that arrives now is no part of this page.
            Some(Absent {
                ids: not_in(&f.ids, &shown).copied().collect(),
                ..Absent::default()
            })
        } else {
            self.absent(f, &shown).await?
        };
        let next = match limit.checked_sub(1) {
            Some(last) if rows.len() > limit => Some(rows[last].key()?),
            _ => None,
        };
        rows.truncate(limit);
        let marks = self
            .marks(f, &rows.iter().collect::<Vec<_>>(), limit)
            .await?;
        let items = rows.into_iter().zip(marks);
        let items = items.map(|(body, marks)| body.item(marks, None));
        let items: Vec<EventItem> = items.collect::<Result<_, _>>()?;
        Ok(Read {
            not_found: self.not_found(absent, &items).await?,
            items,
            next,
        })
    }

    /// The asked ids and coordinates of `f` with no stored event; `None` for a filter with neither. The ids of `shown` are
    /// known to be stored. Another field, the cursor or a later page can hold the others back, so they are read by the id
    /// alone.
    async fn absent(
        &mut self,
        f: &Filter,
        shown: &HashSet<&str>,
    ) -> Result<Option<Absent>, ReadError> {
        if f.ids.is_empty() && f.coordinates.is_empty() {
            return Ok(None);
        }
        let mut absent = Absent::default();
        let others = Filter {
            ids: not_in(&f.ids, shown).copied().collect(),
            ..Filter::default()
        };
        if !others.ids.is_empty() {
            absent.before = Some(self.q.look(Locator::IdIndex).await?);
            let stored = self.stored(&others).await.map_err(|e| match e {
                ReadError::QueryTooBroad { budget, cause, .. } => ReadError::QueryTooBroad {
                    budget,
                    cause,
                    fix: fix(f),
                },
                e => e,
            })?;
            let stored: HashSet<&str> = stored.iter().map(Id::id).collect();
            absent.ids = not_in(&others.ids, &stored).copied().collect();
        }
        if !f.coordinates.is_empty() {
            let current = self.current_versions(f).await?;
            let stored: HashSet<&Coordinates> = current.iter().map(|c| &c.coordinate).collect();
            let of = f.coordinates.iter();
            let of = of.filter(|c| !stored.contains(&coordinate(c)));
            absent.coordinates = of.map(coordinate_text).collect();
        }
        Ok(Some(absent))
    }

    /// The ids of the stored events of `f`, a filter of ids alone.
    async fn stored(&mut self, f: &Filter) -> Result<Vec<Id>, ReadError> {
        let locs = self.locs(f).await?;
        self.bodies(f, None, &locs, &Member::Filter).await
    }

    /// The `not_found` of a page: `absent` without the ids that the page has. `503 index-incomplete` when `id_index` did
    /// not hold every stored event: an id is then missed, not absent.
    async fn not_found(
        &self,
        absent: Option<Absent>,
        items: &[EventItem],
    ) -> Result<Option<Vec<String>>, ReadError> {
        let Some(absent) = absent else {
            return Ok(None);
        };
        let shown: HashSet<&str> = items.iter().map(|i| i.event.id.as_str()).collect();
        let ids: Vec<String> = not_in(&absent.ids, &shown)
            .map(|id| hex::encode(id.0))
            .collect();
        if let (Some(before), false) = (&absent.before, ids.is_empty()) {
            self.q.missed(before).await?;
        }
        Ok(Some([ids, absent.coordinates].concat()))
    }

    /// The number of the distinct events of `f`.
    pub(crate) async fn count(&mut self, f: &Filter) -> Result<u64, ReadError> {
        let mut count = 0u64;
        self.walk(f, None, None, |rows: Vec<Id>| {
            count += u64::try_from(rows.len()).unwrap_or(u64::MAX);
        })
        .await?;
        Ok(count)
    }

    /// Gives `take` the bodies of `f` after `page` in page order, until it has `want` of them or the path has no more.
    async fn walk<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        want: Option<usize>,
        mut take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        if f.relay.is_some() {
            self.relay = self.relay_addresses(f).await?;
        }
        match self.plan {
            Plan::IdIndex => take(self.by_ids(f, page).await?),
            Plan::Address => take(self.by_coordinates(f, page).await?),
            Plan::EventsKey
            | Plan::ByAuthor
            | Plan::Tags
            | Plan::ByTime
            | Plan::Window
            | Plan::RelaySightings => self.newest_first(f, page, want, take).await?,
            // `by_arrival` reads the one, `refused` answered for the other
            Plan::Arrival | Plan::Search => return Err(self.too_broad(TooBroad::NoPath, fix(f))),
        }
        Ok(())
    }

    /// The statement of a path that reads newest first.
    fn source<T: Item>(&self, f: &Filter, page: Option<Key>) -> Result<Source, ReadError> {
        let (locator, pk, id, bytes, key, in_order) = match self.plan {
            // `FINAL` merges every body of the range, whatever the `LIMIT`.
            Plan::EventsKey => {
                return Ok(Source {
                    select: format!(
                        "SELECT {} FROM bigbrotr.events AS e FINAL WHERE {}",
                        T::COLUMNS,
                        exact(f, page, self.plan)
                    ),
                    at: "e.created_at",
                    id: "e.id",
                    tail: String::new(),
                    in_order: false,
                    bytes: 32,
                    locator: None,
                });
            }
            Plan::RelaySightings => {
                return Ok(Source {
                    select: format!(
                        "SELECT DISTINCT created_at, lower(hex(id)) AS idp FROM bigbrotr.sightings \
                         WHERE relay IN ({})",
                        join(&self.relay)
                    ),
                    at: "created_at",
                    id: "id",
                    tail: self.in_order(),
                    in_order: true,
                    bytes: 32,
                    locator: Some(Locator::IdIndex),
                });
            }
            Plan::ByAuthor => {
                let mut authors: Vec<String> = f.authors.iter().map(|a| unhex(&a.0[..8])).collect();
                authors.sort();
                authors.dedup();
                let key = one_of("pk8", &authors);
                (Locator::ByAuthor, "pk8", "id8", 8, key, authors.len() == 1)
            }
            Plan::Tags => {
                // The first tag of the filter is the locator; the others are conditions on the bodies.
                let (letter, values) = f
                    .tags
                    .iter()
                    .next()
                    .ok_or_else(|| self.too_broad(TooBroad::NoPath, fix(f)))?;
                let param = format!("{{{}:Array(String)}}", tag_param(*letter));
                let value = if values.len() == 1 {
                    format!("value = {param}[1]")
                } else {
                    format!("value IN {param}")
                };
                let kinds = if f.kinds.is_empty() {
                    String::new()
                } else {
                    format!(" AND kind IN ({})", join(&f.kinds))
                };
                let key = format!("name = '{letter}' AND {value}{kinds}");
                (Locator::Tags, "pk4", "id4", 4, key, values.len() == 1)
            }
            // The window: every kind, so also one that no table lists yet.
            _ if f.kinds.is_empty() => (Locator::ByTime, "pk4", "id8", 8, "1".to_owned(), false),
            _ => {
                let key = one_of("kind", &f.kinds);
                (Locator::ByTime, "pk4", "id8", 8, key, f.kinds.len() == 1)
            }
        };
        Ok(Source {
            select: format!(
                "SELECT DISTINCT kind, created_at, lower(hex({pk})) AS pk, lower(hex({id})) AS idp \
                 FROM bigbrotr.{} WHERE {key}",
                locator.as_str()
            ),
            at: "created_at",
            id,
            tail: if in_order {
                format!(" WITH TIES{}", self.in_order())
            } else {
                " WITH TIES".to_owned()
            },
            in_order,
            bytes,
            locator: Some(locator),
        })
    }

    /// A path that reads newest first. A page of an incomplete locator lacks events and does not show it, so a walk of
    /// one is `503 index-incomplete`: before its first read, and after its last one when a rebuild began meanwhile. The
    /// sightings of a relay show an event that `id_index` lacks, so there only the miss of an event is (`decide`).
    async fn newest_first<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        want: Option<usize>,
        take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        let source = self.source::<T>(f, page)?;
        let before = match source.locator {
            Some(locator) => Some(self.q.look(locator).await?),
            None => None,
        };
        let w = Walk {
            f,
            page,
            source,
            before,
        };
        let walked = w
            .before
            .as_ref()
            .filter(|_| self.plan != Plan::RelaySightings);
        if let Some(before) = walked {
            before.complete()?;
        }
        self.slices(&w, want, take).await?;
        match walked {
            Some(before) => self.q.missed(before).await,
            None => Ok(()),
        }
    }

    /// The range of `w` in slices, each in one or more statements, and the reads that follow the rows of a statement. A
    /// count (`want` none) is not sliced.
    async fn slices<T: Item>(
        &mut self,
        w: &Walk<'_>,
        want: Option<usize>,
        mut take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        let (f, page) = (w.f, w.page);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut slicer = Slicer::new(f.since, now, self.budget.max_rows_to_read);
        let mut start = w.first();
        // The rows of the next statement. Where the first one reads the row of the cursor again, that row is none of the
        // page.
        let again = usize::from(page.is_some() && w.source.bytes < 32);
        let mut n = want.map_or(BATCH, |want| want + again);
        let mut have = 0;
        'slices: while slicer.reaches(start.at) {
            let (slice, estimate) = match want {
                Some(_) => self.slice(w, &mut slicer, &start).await?,
                None => self.whole(w, &slicer, &start).await?,
            };
            // Whether rows of the slice can be left: with an estimate of 0 no granule can hold one.
            let mut more = estimate > 0;
            while more {
                let need = want.map_or(usize::MAX, |want| want.saturating_sub(have));
                let sql = w.source.newest(&slice, &start, n);
                let batch = match self.plan {
                    Plan::EventsKey => Batch::Bodies(self.fetch(&sql, f).await?),
                    Plan::RelaySightings => Batch::Seen(self.fetch(&sql, f).await?),
                    _ => Batch::Locs(self.fetch(&sql, f).await?),
                };
                let groups = batch.groups();
                if groups.is_empty() {
                    break;
                }
                let (rows, decided) = self.decide(w, batch, &groups, need).await?;
                have += rows.len();
                take(rows);
                if want.is_some_and(|want| have >= want) {
                    return Ok(());
                }
                more = decided < groups.len() || groups.len() >= n;
                // For a rare match the next statement is longer. A sorted one costs its range whatever its rows; one in
                // key order costs its rows, so it grows by steps.
                n = if w.source.in_order { n * 2 } else { BATCH }.min(BATCH);
                n = want.map_or(n, |want| n.max(want.saturating_sub(have)));
                if more {
                    start = Start::after(&groups[decided - 1]);
                    // A sorted read reads its whole range with each statement, so each is a slice of its own.
                    if !w.source.in_order {
                        continue 'slices;
                    }
                }
            }
            match slicer.below(&slice) {
                Some(top) => start = Start::at(Some(top)),
                None => break,
            }
        }
        Ok(())
    }

    /// The slice that the walk reads now from `start`, with its estimate, which is counted
    /// (docs/spec/api.md#read-paths, "Slices"); `422` when a slice of one second does not fit.
    async fn slice(
        &mut self,
        w: &Walk<'_>,
        slicer: &mut Slicer,
        start: &Start,
    ) -> Result<(Slice, u64), ReadError> {
        let in_order = w.source.in_order;
        let mut slice = slicer.next(start.at);
        let whole = Some(slicer.whole(start.at)).filter(|whole| whole.from < slice.from);
        if let (Some(whole), true) = (whole, in_order && slicer.is_new())
            && let Some(rows) = self.estimated(&w.source.range(&whole, start), w.f).await?
            && slicer.fits(&whole, rows)
            && self.has_room(rows)
        {
            self.spent += rows;
            slicer.take(&whole, rows);
            return Ok((whole, rows));
        }
        let mut halved = false;
        let mut rows = loop {
            let rows = self.estimated(&w.source.range(&slice, start), w.f).await?;
            if let Some(rows) = rows
                && slicer.fits(&slice, rows)
                && self.has_room(rows)
            {
                break rows;
            }
            slice = slicer
                .halved(&slice)
                .ok_or_else(|| self.over(rows, fewer(self.plan, w.f)))?;
            halved = true;
        };
        if let (Some(whole), false) = (whole, in_order || halved)
            && let Some(rest) = self.estimated(&w.source.range(&whole, start), w.f).await?
            && slicer.takes_rest(&whole, rest, rows)
            && self.has_room(rest)
        {
            slice = whole;
            rows = rest;
        }
        self.spent += rows;
        slicer.take(&slice, rows);
        Ok((slice, rows))
    }

    /// Everything from `start` on as one slice, for a count: `422` when it does not fit.
    async fn whole(
        &mut self,
        w: &Walk<'_>,
        slicer: &Slicer,
        start: &Start,
    ) -> Result<(Slice, u64), ReadError> {
        let slice = slicer.whole(start.at);
        let rows = self.estimate(&w.source.range(&slice, start), w.f).await?;
        Ok((slice, rows))
    }

    /// Makes every read that follows the rows of `batch` (their `id_index` rows, their bodies, the sightings of the
    /// bodies for a `relay` condition), for as many of the rows as fit: the bodies that `f` holds, and how many rows
    /// are decided.
    async fn decide<T: Item>(
        &mut self,
        w: &Walk<'_>,
        batch: Batch<T>,
        groups: &[Group],
        need: usize,
    ) -> Result<(Vec<T>, usize), ReadError> {
        let (f, page, plan) = (w.f, w.page, self.plan);
        let (relay, is_condition) = (self.relay.clone(), self.relay_is_condition(f));
        // The sightings of the first n rows, for a `relay` condition on the path of another field.
        let seen = |n: usize| is_condition.then(|| sightings(&relay, &groups[..n]));
        match batch {
            Batch::Bodies(mut rows) => {
                let n = self
                    .fitting(f, groups, need, |n| seen(n).into_iter().collect())
                    .await?;
                rows.truncate(n);
                Ok((self.seen_on_relay(f, rows).await?, n))
            }
            Batch::Locs(locs) => {
                let member = Member::Prefix(w.source.bytes);
                let bodies = |n: usize| body_reads::<T>(plan, f, page, &locs[..n], &member);
                let n = self
                    .fitting(f, groups, need, |n| {
                        bodies(n).into_iter().chain(seen(n)).collect()
                    })
                    .await?;
                let rows = self.fetch_bodies(f, &bodies(n)).await?;
                Ok((self.seen_on_relay(f, rows).await?, n))
            }
            Batch::Seen(_) => {
                let ids: Vec<String> = groups.iter().map(|(_, id)| id.clone()).collect();
                let prefixes: Vec<String> = ids.iter().map(|id| prefix(id)).collect();
                let n = self
                    .fitting(f, groups, need, |n| vec![id_index(&prefixes[..n])])
                    .await?;
                let locs: Vec<Loc> = self.fetch(&id_index(&prefixes[..n]), f).await?;
                let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
                if let Some(before) = &w.before
                    && prefixes[..n].iter().any(|p| !found.contains(p.as_str()))
                {
                    self.q.missed(before).await?;
                }
                let bodies = |n: usize| {
                    let of: HashSet<&str> = prefixes[..n].iter().map(String::as_str).collect();
                    let locs: Vec<Loc> = locs
                        .iter()
                        .filter(|l| of.contains(l.idp.as_str()))
                        .cloned()
                        .collect();
                    body_reads::<T>(plan, f, page, &locs, &Member::Ids(&ids[..n]))
                };
                let n = self.fitting(f, &groups[..n], need, bodies).await?;
                Ok((self.fetch_bodies(f, &bodies(n)).await?, n))
            }
        }
    }

    /// How many of the first rows of `groups` have following reads (`reads`, for the first n rows) that fit what is
    /// left of the budget together; their estimates are counted. While they do not fit, the first half of the rows, up
    /// to the end of a group, down to the `need` rows that the page lacks; then `422`.
    async fn fitting(
        &mut self,
        f: &Filter,
        groups: &[Group],
        need: usize,
        reads: impl Fn(usize) -> Vec<String>,
    ) -> Result<usize, ReadError> {
        let mut asked = groups.len();
        loop {
            let mut n = asked;
            while n < groups.len() && groups[n] == groups[n - 1] {
                n += 1;
            }
            // `None`: over the row limit of the user
            let mut sum = Some(0u64);
            for sql in reads(n) {
                let rows = self.estimated(&sql, f).await?;
                sum = sum.zip(rows).map(|(a, b)| a.saturating_add(b));
                if !sum.is_some_and(|s| self.has_room(s)) {
                    break;
                }
            }
            if let Some(sum) = sum
                && self.has_room(sum)
            {
                self.spent += sum;
                return Ok(n);
            }
            if asked <= need {
                let mut fix = fix(f);
                if need != usize::MAX && f.limit > 1 {
                    fix.insert(0, "lower limit".to_owned());
                }
                return Err(self.over(sum, fix));
            }
            asked = (asked / 2).max(need);
        }
    }

    /// `ids`: their `id_index` rows, then their bodies; with `coordinates` too, only the bodies that are the current
    /// version of an asked coordinate. A miss in an incomplete `id_index` is `503 index-incomplete`: the record may
    /// hold the event.
    async fn by_ids<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Vec<T>, ReadError> {
        let before = self.q.look(Locator::IdIndex).await?;
        let locs = self.locs(f).await?;
        let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
        let missed = f
            .ids
            .iter()
            .any(|i| !found.contains(hex::encode(&i.0[..8]).as_str()));
        if missed {
            self.q.missed(&before).await?;
        }
        let mut rows: Vec<T> = self.bodies(f, page, &locs, &Member::Filter).await?;
        if !f.coordinates.is_empty() && !rows.is_empty() {
            // no key range of this path reads `coordinates`, and no column holds "current": the winners decide
            let current: HashSet<String> = self
                .current_versions(f)
                .await?
                .into_iter()
                .map(|c| c.body.idp)
                .collect();
            rows.retain(|r| current.contains(r.id()));
        }
        self.estimate_seen(f, &rows).await?;
        self.seen_on_relay(f, rows).await
    }

    /// The `id_index` rows of the ids of `f`.
    async fn locs(&mut self, f: &Filter) -> Result<Vec<Loc>, ReadError> {
        let prefixes: Vec<String> = f.ids.iter().map(|i| hex::encode(&i.0[..8])).collect();
        let sql = id_index(&prefixes);
        self.estimate(&sql, f).await?;
        self.fetch(&sql, f).await
    }

    /// `coordinates`: the current version of each, then the bodies of these winners under the whole filter.
    async fn by_coordinates<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Vec<T>, ReadError> {
        let current = self.current_versions(f).await?;
        let locs: Vec<Loc> = current.into_iter().map(|c| c.body).collect();
        let ids: Vec<String> = locs.iter().map(|l| l.idp.clone()).collect();
        let rows = self.bodies(f, page, &locs, &Member::Ids(&ids)).await?;
        self.estimate_seen(f, &rows).await?;
        self.seen_on_relay(f, rows).await
    }

    /// The current version of each coordinate of `f`: the versions of
    /// each (kind, pubkey) from the key of `events`, the arrival of each version of an asked coordinate from the key
    /// of `sightings`, then the winner of each coordinate (docs/spec/data.md#current-state, future rule included). A
    /// few statements for any number of coordinates, each estimated and bounded as every read of the path.
    async fn current_versions(&mut self, f: &Filter) -> Result<Vec<Current>, ReadError> {
        if let Some(current) = &self.current {
            return Ok(current.clone());
        }
        let mut pairs: Vec<(u16, String)> = f
            .coordinates
            .iter()
            .map(|c| (c.kind.0, hex::encode(c.pubkey.0)))
            .collect();
        pairs.sort();
        pairs.dedup();
        let mut versions: Vec<Version> = Vec::new();
        for chunk in pairs.chunks(TERMS) {
            let ranges: Vec<String> = chunk
                .iter()
                .map(|(kind, pk)| format!("(e.kind = {kind} AND e.pubkey = unhex('{pk}'))"))
                .collect();
            let sql = format!(
                "SELECT e.kind AS kind, lower(hex(e.pubkey)) AS pk, e.created_at AS created_at, \
                 lower(hex(e.id)) AS id, e.ins AS ins, \
                 arrayFirst(t -> t[1] = 'd', e.tags)[2] AS d \
                 FROM bigbrotr.events AS e FINAL WHERE {}",
                ranges.join(" OR ")
            );
            self.estimate(&sql, f).await?;
            versions.extend(self.fetch::<Version>(&sql, f).await?);
        }
        let asked: HashSet<Coordinates> = f.coordinates.iter().map(coordinate).collect();
        versions.retain(|v| asked.contains(&v.coordinate()));
        let mut arrivals: HashMap<String, i64> = HashMap::new();
        for chunk in versions.chunks(TERMS) {
            let keys: Vec<String> = chunk
                .iter()
                .map(|v| format!("({}, unhex('{}'))", v.created_at, v.id))
                .collect();
            let sql = format!(
                "SELECT lower(hex(id)), toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings \
                 WHERE (created_at, id) IN ({}) GROUP BY id",
                keys.join(", ")
            );
            self.estimate(&sql, f).await?;
            arrivals.extend(self.fetch::<(String, i64)>(&sql, f).await?);
        }
        let current: Vec<Current> = current(&versions, &arrivals)
            .into_iter()
            .map(|v| Current {
                coordinate: v.coordinate(),
                body: Loc {
                    kind: v.kind,
                    created_at: v.created_at,
                    pk: prefix(&v.pk),
                    idp: v.id.clone(),
                },
            })
            .collect();
        self.current = Some(current.clone());
        Ok(current)
    }

    /// The bodies of the key ranges of `locs` that `member` takes and `f` holds, after `page`, in page order, each read
    /// after its own estimate.
    async fn bodies<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        locs: &[Loc],
        member: &Member<'_>,
    ) -> Result<Vec<T>, ReadError> {
        let mut out: Vec<T> = Vec::new();
        for sql in body_reads::<T>(self.plan, f, page, locs, member) {
            self.estimate(&sql, f).await?;
            out.extend(self.fetch::<T>(&sql, f).await?);
        }
        Ok(in_page_order(out))
    }

    /// The rows of `reads`, statements of `body_reads` that `fitting` counted, in page order.
    async fn fetch_bodies<T: Item>(
        &self,
        f: &Filter,
        reads: &[String],
    ) -> Result<Vec<T>, ReadError> {
        let mut out: Vec<T> = Vec::new();
        for sql in reads {
            out.extend(self.fetch::<T>(sql, f).await?);
        }
        Ok(in_page_order(out))
    }

    /// Whether `rows` are filtered by `seen_on_relay`: a `relay` condition on a path that is not the relay's own.
    fn relay_is_condition(&self, f: &Filter) -> bool {
        f.relay.is_some() && self.plan != Plan::RelaySightings
    }

    /// Estimates and counts the read of `seen_on_relay` for `rows`.
    async fn estimate_seen<T: Item>(&mut self, f: &Filter, rows: &[T]) -> Result<(), ReadError> {
        if self.relay_is_condition(f) && !rows.is_empty() {
            let sql = sightings(&self.relay, &keys(rows));
            self.estimate(&sql, f).await?;
        }
        Ok(())
    }

    /// `rows` that were seen on the relay of `f` (any address of it), for a path that is not the relay's own. The
    /// caller has counted the estimate of this read.
    async fn seen_on_relay<T: Item>(&self, f: &Filter, rows: Vec<T>) -> Result<Vec<T>, ReadError> {
        if !self.relay_is_condition(f) || rows.is_empty() {
            return Ok(rows);
        }
        let sql = sightings(&self.relay, &keys(&rows));
        let seen: HashSet<String> = self.fetch::<String>(&sql, f).await?.into_iter().collect();
        Ok(rows.into_iter().filter(|r| seen.contains(r.id())).collect())
    }

    fn in_order(&self) -> String {
        if self.q.limits_in_profile {
            return String::new();
        }
        format!(" {IN_ORDER}")
    }

    /// The registry ids of every address of the relay of `f`: the addresses that the relay map counts as its
    /// canonical relay. A URL that the registry does not hold is `404`, and so is one whose secret path the core hides.
    async fn relay_addresses(&self, f: &Filter) -> Result<Vec<u32>, ReadError> {
        if self.q.hides_paths && f.relay.as_ref().is_some_and(RelayUrl::secret_path) {
            return Err(ReadError::NotFound {
                what: Sought::Relay,
            });
        }
        let canonical = "dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id)";
        let ids: Vec<u32> = self
            .fetch(
                &format!(
                    "SELECT DISTINCT id FROM bigbrotr.relays WHERE {canonical} IN \
                     (SELECT {canonical} FROM bigbrotr.relays WHERE url = {{relay:String}}) ORDER BY id"
                ),
                f,
            )
            .await?;
        if ids.is_empty() {
            return Err(ReadError::NotFound {
                what: Sought::Relay,
            });
        }
        Ok(ids)
    }

    /// The time left to the request; none left is `422 query-too-broad`.
    fn remaining(&self, f: &Filter) -> Result<Duration, ReadError> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(self.too_broad(TooBroad::Time(Some(self.rows(self.spent))), fix(f)));
        }
        Ok(left)
    }

    /// The rows that `sql` would read. `None`: they pass the row limit of the user, and the engine, which counts them as
    /// for the read, refused the estimate itself.
    async fn estimated(&self, sql: &str, f: &Filter) -> Result<Option<u64>, ReadError> {
        // the columns of the answer: database, table, parts, rows, marks
        match self
            .fetch_as::<(String, String, u64, u64, u64)>(
                &format!("EXPLAIN ESTIMATE {sql}"),
                f,
                ESTIMATE,
            )
            .await
        {
            Ok(rows) => Ok(Some(rows.iter().map(|r| r.3).fold(0, u64::saturating_add))),
            Err(ReadError::QueryTooBroad {
                cause: TooBroad::RowLimit(_),
                ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether `rows` more fit the budget of the request, beside what it keeps for the marks.
    fn has_room(&self, rows: u64) -> bool {
        self.spent.saturating_add(rows) <= self.budget.max_rows_to_read - self.kept
    }

    /// Adds the estimate of `sql` to the request, and gives it; past the budget, `422 query-too-broad`.
    async fn estimate(&mut self, sql: &str, f: &Filter) -> Result<u64, ReadError> {
        match self.estimated(sql, f).await? {
            Some(rows) if self.has_room(rows) => {
                self.spent += rows;
                Ok(rows)
            }
            rows => Err(self.over(rows, fix(f))),
        }
    }

    /// The refusal of a read that takes `rows`; `None`: the engine refused to estimate them.
    fn over(&self, rows: Option<u64>, fix: Vec<String>) -> ReadError {
        let cause = match rows {
            None => TooBroad::RowLimit(None),
            Some(n) if n > self.budget.max_rows_to_read => TooBroad::OverBudget(self.rows(n)),
            Some(n) => TooBroad::OverRest(self.rows(n)),
        };
        self.too_broad(cause, fix)
    }

    fn too_broad(&self, cause: TooBroad, fix: Vec<String>) -> ReadError {
        ReadError::QueryTooBroad {
            budget: Some(self.budget),
            cause,
            fix,
        }
    }

    fn rows(&self, rows: u64) -> Estimate {
        Estimate {
            rows,
            plan: self.plan,
        }
    }

    async fn fetch<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        f: &Filter,
    ) -> Result<Vec<T>, ReadError> {
        self.fetch_as(sql, f, READ).await
    }

    /// The rows of `sql`, as the user of the query core, under the limits of the budget. The values of the tags and
    /// the relay URL go as query parameters, never into the text. A limit that ClickHouse reached is `422`.
    async fn fetch_as<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        f: &Filter,
        step: &str,
    ) -> Result<Vec<T>, ReadError> {
        // With a row limit the engine would refuse to plan an estimate of a range over it.
        let rows = (step == READ).then_some(self.budget.max_rows_to_read);
        let log = format!("query {} {step}", self.plan.as_str());
        let left = self.remaining(f)?;
        let mut query = self.q.statement(sql, left, rows, log);
        let uses = |name: &str| sql.contains(&format!("{{{name}:"));
        if uses("ids") {
            let ids: Vec<String> = f.ids.iter().map(|i| hex::encode(i.0)).collect();
            query = query.param("ids", ids);
        }
        if uses("authors") {
            let authors: Vec<String> = f.authors.iter().map(|a| hex::encode(a.0)).collect();
            query = query.param("authors", authors);
        }
        for (letter, values) in &f.tags {
            let name = tag_param(*letter);
            if uses(&name) {
                query = query.param(&name, values);
            }
        }
        if let (Some(relay), true) = (&f.relay, uses("relay")) {
            query = query.param("relay", relay.as_str());
        }
        // The profile of `reader_public` gives each statement the time of a whole request.
        let answer = tokio::time::timeout(left, query.fetch_all()).await;
        match answer.unwrap_or(Err(clickhouse::error::Error::TimedOut)) {
            Ok(rows) => Ok(rows),
            // the hard limits of the budget
            Err(source) => Err(match Limit::of(&source) {
                Some(Limit::Rows) => {
                    // A range that the engine refuses to estimate has no number.
                    let counted = (step == READ).then(|| self.rows(self.spent));
                    self.too_broad(TooBroad::RowLimit(counted), fix(f))
                }
                Some(Limit::Time) => {
                    self.too_broad(TooBroad::Time(Some(self.rows(self.spent))), fix(f))
                }
                Some(Limit::Memory) => {
                    self.too_broad(TooBroad::Memory(Some(self.rows(self.spent))), fix(f))
                }
                None => ReadError::Store(bigbrotr_store::Error::ClickHouse {
                    at: format!("read the path {} ({step})", self.plan.as_str()),
                    source,
                }),
            }),
        }
    }
}

/// The ids of `asked` that are not in `known` (lower-case hex), in their order.
fn not_in<'a>(asked: &'a [EventId], known: &HashSet<&str>) -> impl Iterator<Item = &'a EventId> {
    asked
        .iter()
        .filter(|id| !known.contains(hex::encode(id.0).as_str()))
}

/// The read of the `id_index` rows of these id prefixes (16 hex characters each).
fn id_index(prefixes: &[String]) -> String {
    let list = prefixes.iter().map(|p| format!("unhex('{p}')"));
    format!(
        "SELECT DISTINCT kind, created_at, lower(hex(pk4)) AS pk, lower(hex(id8)) AS idp \
         FROM bigbrotr.id_index WHERE id8 IN ({})",
        join(list)
    )
}

/// The reads of the bodies of the key ranges of `locs` that `member` takes and `f` holds, after `page`: a statement
/// for each `TERMS` rows, in page order inside it.
fn body_reads<T: Item>(
    plan: Plan,
    f: &Filter,
    page: Option<Key>,
    locs: &[Loc],
    member: &Member<'_>,
) -> Vec<String> {
    let read = |chunk: &[Loc]| {
        let terms: Vec<String> = chunk
            .iter()
            .map(|l| {
                format!(
                    "(e.kind = {} AND startsWith(e.pubkey, unhex('{}')) AND e.created_at = {})",
                    l.kind, l.pk, l.created_at
                )
            })
            .collect();
        let member = match member {
            Member::Prefix(n) => {
                let groups = chunk
                    .iter()
                    .map(|l| format!("({}, unhex('{}'))", l.created_at, l.idp));
                format!(
                    " AND (e.created_at, substring(e.id, 1, {n})) IN ({})",
                    join(groups)
                )
            }
            Member::Ids(ids) => {
                // only the ids of this chunk: the text of a statement with parameters is one form field
                let prefixes: HashSet<String> = chunk.iter().map(|l| prefix(&l.idp)).collect();
                let ids = ids
                    .iter()
                    .filter(|i| prefixes.contains(&prefix(i)))
                    .map(|i| format!("unhex('{i}')"));
                format!(" AND e.id IN ({})", join(ids))
            }
            Member::Filter => String::new(),
        };
        format!(
            "SELECT {} FROM bigbrotr.events AS e FINAL WHERE ({}){member} AND {} \
             ORDER BY created_at DESC, id",
            T::COLUMNS,
            terms.join(" OR "),
            exact(f, page, plan)
        )
    };
    locs.chunks(TERMS).map(read).collect()
}

/// The bodies of several statements in page order, each once: the rows of one group can be in two statements.
fn in_page_order<T: Item>(mut rows: Vec<T>) -> Vec<T> {
    rows.sort_by(|a, b| (b.created_at(), a.id()).cmp(&(a.created_at(), b.id())));
    rows.dedup_by(|a, b| a.id() == b.id());
    rows
}

/// The keys of bodies in `sightings`.
fn keys<T: Item>(rows: &[T]) -> Vec<Group> {
    rows.iter()
        .map(|r| (r.created_at(), r.id().to_owned()))
        .collect()
}

/// The read of the ids among `keys` that a relay of `relays` gave. A key with a prefix of its id is for an estimate,
/// before the body is read: the key of `sightings` starts with (`created_at`, `id`), so its range holds that of the id.
fn sightings(relays: &[u32], keys: &[Group]) -> String {
    let whole = keys.iter().all(|(_, id)| id.len() == 64);
    let range = if whole {
        let keys = keys.iter().map(|(at, id)| format!("({at}, unhex('{id}'))"));
        format!("(created_at, id) IN ({})", join(keys))
    } else {
        let keys: Vec<String> = keys
            .iter()
            .map(|(at, id)| format!("(created_at = {at} AND startsWith(id, unhex('{id}')))"))
            .collect();
        format!("({})", keys.join(" OR "))
    };
    format!(
        "SELECT DISTINCT lower(hex(id)) FROM bigbrotr.sightings WHERE {range} AND relay IN ({})",
        join(relays)
    )
}

/// `<column> = <value>` for one value, else `<column> IN (...)`: with `IN`, also of one value, the engine does not
/// read in key order but sorts the whole range.
fn one_of<T: std::fmt::Display>(column: &str, values: &[T]) -> String {
    match values {
        [one] => format!("{column} = {one}"),
        _ => format!("{column} IN ({})", join(values)),
    }
}

/// The conditions of `f` on a body of `events AS e`, and the position after `page`: exact, so a key range that holds
/// more than the filter gives only its bodies.
///
/// A list goes as a query parameter where no key range reads it: the text of a statement with parameters is a form
/// field of at most `FIELD_BYTES`, and 1,000 ids and 1,000 authors as literals pass it.
fn exact(f: &Filter, page: Option<Key>, plan: Plan) -> String {
    let mut c = vec!["1".to_owned()];
    if !f.ids.is_empty() {
        c.push("has({ids:Array(String)}, lower(hex(e.id)))".to_owned());
    }
    if !f.authors.is_empty() {
        c.push(if plan == Plan::EventsKey {
            // the key range of the path: literals, which the primary key reads
            format!(
                "e.pubkey IN ({})",
                join(f.authors.iter().map(|a| unhex(&a.0)))
            )
        } else {
            "has({authors:Array(String)}, lower(hex(e.pubkey)))".to_owned()
        });
    }
    if !f.kinds.is_empty() {
        c.push(format!("e.kind IN ({})", join(&f.kinds)));
    }
    let window = window(f, "e.created_at");
    if let Some(w) = window.strip_prefix(" AND ") {
        c.push(w.to_owned());
    }
    // NIP-01: a tag whose name is the letter and whose first value is one of the values; a tag with no value is no
    // match, as the `tags` locator holds none.
    for letter in f.tags.keys() {
        c.push(format!(
            "arrayExists(t -> length(t) >= 2 AND t[1] = '{letter}' AND has({{{}:Array(String)}}, t[2]), e.tags)",
            tag_param(*letter)
        ));
    }
    if let Some(k) = page {
        c.push(format!(
            "(e.created_at < {at} OR (e.created_at = {at} AND e.id > {}))",
            unhex(&k.id.0),
            at = k.at
        ));
    }
    c.join(" AND ")
}

/// ` AND <column> >= since AND <column> <= until`, the parts the filter has.
fn window(f: &Filter, column: &str) -> String {
    let mut out = String::new();
    if let Some(s) = f.since {
        out.push_str(&format!(" AND {column} >= {s}"));
    }
    if let Some(u) = f.until {
        out.push_str(&format!(" AND {column} <= {u}"));
    }
    out
}

/// The query parameter of the values of a tag, by the code of its letter: `t` and `T` are two tags, and the names of
/// parameters are form fields, whose case the engine need not keep.
fn tag_param(letter: char) -> String {
    format!("tv_{}", u32::from(letter))
}

/// The 8-byte prefix of an id in lower-case hex, as `id_index` and `by_time` hold it.
fn prefix(id: &str) -> String {
    id.chars().take(16).collect()
}

fn unhex(bytes: &[u8]) -> String {
    format!("unhex('{}')", hex::encode(bytes))
}

fn join<T: ToString>(items: impl IntoIterator<Item = T>) -> String {
    items
        .into_iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The id of a row that this crate read as lower-case hex.
fn event_id(text: &str) -> Result<EventId, ReadError> {
    hex::decode(text)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .map(EventId)
        .ok_or_else(|| ReadError::Row {
            view: "events",
            detail: "an id that is not 64 hex".to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged(values: Vec<String>) -> Filter {
        let mut f = Filter {
            limit: 100,
            ..Filter::default()
        };
        f.tags.insert('t', values);
        f
    }

    fn version(kind: u16, created_at: u64, id: u8, d: &str) -> Version {
        Version {
            kind,
            pk: "11".repeat(32),
            created_at,
            id: format!("{id:02x}").repeat(32),
            ins: 20_785,
            d: d.to_owned(),
        }
    }

    fn coordinate(kind: u16, d: &str) -> Coordinate {
        Coordinate {
            kind: bigbrotr_core::Kind(kind),
            pubkey: bigbrotr_core::PubKey([0x11; 32]),
            d: d.to_owned(),
        }
    }

    // Property: the current version of a coordinate is the highest `created_at` among the versions that compete, the
    // lowest id at a tie; a version more than a day after its arrival does not compete, its arrival is its first
    // sighting or else the end of its insert day; an addressable coordinate takes only the versions of its `d`, and
    // a replaceable one takes every version, whatever its `d`. Source of truth: the table of
    // docs/spec/data.md#current-state, applied by hand to the versions below.
    #[test]
    fn current_version() {
        // the end of the insert day 20785 (2026-11-28) is 1,795,910,400 s
        let end = 1_795_910_400;
        let versions = [
            version(0, end - 10, 1, ""),
            version(0, end - 10, 2, "x"),
            // from the future: more than a day after the end of its insert day, no sighting
            version(0, end + 86_401, 3, ""),
            // a day after its first sighting at most: competes, at the limit
            version(0, end + 200_000, 4, ""),
            version(30023, end - 5, 5, "a"),
            version(30023, end - 1, 6, ""),
            version(30023, end - 2, 7, "b"),
        ];
        let mut arrivals = HashMap::new();
        arrivals.insert(
            "04".repeat(32),
            i64::try_from(end + 200_000 - 86_400).unwrap_or(0) * 1000,
        );
        // a sighting earlier than the end of its day: now from the future
        arrivals.insert(
            "07".repeat(32),
            i64::try_from(end - 2 - 86_401).unwrap_or(0) * 1000,
        );
        let id = |arrivals: &HashMap<String, i64>, c: &Coordinate| {
            let key = super::coordinate(c);
            let of_c: Vec<Version> = versions
                .iter()
                .filter(|v| v.coordinate() == key)
                .cloned()
                .collect();
            let won = current(&of_c, arrivals);
            assert!(won.len() <= 1);
            won.first().map(|v| v.id[..2].to_owned())
        };
        assert_eq!(id(&arrivals, &coordinate(0, "")), Some("04".to_owned()));
        arrivals.remove(&"04".repeat(32));
        // with no sighting, 4 is from the future too; 1 and 2 tie, the lowest id wins, whatever its `d`
        assert_eq!(id(&arrivals, &coordinate(0, "")), Some("01".to_owned()));
        assert_eq!(
            id(&arrivals, &coordinate(30023, "a")),
            Some("05".to_owned())
        );
        assert_eq!(id(&arrivals, &coordinate(30023, "b")), None);
        assert_eq!(id(&arrivals, &coordinate(30023, "")), Some("06".to_owned()));
        assert_eq!(id(&arrivals, &coordinate(30023, "c")), None);
        assert_eq!(id(&arrivals, &coordinate(3, "")), None);
    }

    // Property: the size of a parameter is the length of the text that the `clickhouse` crate sends for it, and a tag
    // whose values pass the form field of the engine is `400 invalid-filter` naming the tag, before any read, while
    // 1,000 values of 64 characters pass. Source of truth: the escape of `clickhouse` 0.15 (`sql/escape.rs`: `\\`,
    // `'`, backtick, tab, line feed) written out by hand, and `http_max_field_value_size` of ClickHouse (131,072).
    #[test]
    fn long_tag_values() {
        let text = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(param_bytes(&text(&["a'b", "c"])), r"['a\'b','c']".len());
        assert_eq!(
            param_bytes(&text(&["\t\n`\\"])),
            "['\\\t\\\n\\`\\\\']".len()
        );

        let fits = tagged((0..1_000).map(|i| format!("{i:064x}")).collect());
        assert!(refused(Plan::Tags, &fits, Budget::OPERATOR).is_none());
        let long = tagged((0..1_000).map(|i| format!("{i:0200}")).collect());
        match refused(Plan::Tags, &long, Budget::OPERATOR) {
            Some(ReadError::InvalidFilter { errors }) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].field, "#t");
            }
            other => panic!("{other:?}"),
        }
        // at the limit and one byte over
        let one = |n: usize| tagged(vec!["x".repeat(n)]);
        assert!(refused(Plan::Tags, &one(FIELD_BYTES - 4), Budget::OPERATOR).is_none());
        assert!(refused(Plan::Tags, &one(FIELD_BYTES - 3), Budget::OPERATOR).is_some());
    }

    // Property: a refused slice names fewer values of each field of the key of its path that has several, in place of
    // a field to add, and with one value the fields to add; a field that is no part of the key is not named. Source of
    // truth: docs/spec/api.md#read-paths ("The refusal") and the keys of the read path table.
    #[test]
    fn fewer_values() {
        let author = |i: u8| bigbrotr_core::PubKey([i; 32]);
        let f = Filter {
            authors: vec![author(1), author(2)],
            kinds: vec![1, 7],
            ..tagged(vec!["a".to_owned(), "b".to_owned()])
        };
        let sql = "use SQL for scans";
        for (plan, expected) in [
            (Plan::EventsKey, vec!["fewer authors", "fewer kinds", sql]),
            (Plan::ByAuthor, vec!["fewer authors", sql]),
            (Plan::Tags, vec!["fewer #t values", sql]),
            (Plan::ByTime, vec!["fewer kinds", sql]),
        ] {
            assert_eq!(fewer(plan, &f), expected, "{plan:?}");
        }
        let one = Filter {
            kinds: vec![1],
            ..Filter::default()
        };
        let narrow = "narrow since/until";
        assert_eq!(fewer(Plan::ByTime, &one), ["add authors", narrow, sql]);
        assert_eq!(
            fewer(Plan::Window, &Filter::default()),
            ["add authors", "add kinds", narrow, sql]
        );
    }

    // Property: a body that two statements of one batch gave is on the page once, and the page is in its order. Source
    // of truth: docs/spec/api.md#pagination (`created_at` DESC, `id` ASC).
    #[test]
    fn a_body_once() {
        let id = |created_at: u64, id: &str| Id {
            id: id.to_owned(),
            created_at,
        };
        let rows = in_page_order(vec![
            id(5, "aa"),
            id(3, "bb"),
            id(5, "aa"),
            id(5, "0c"),
            id(3, "ab"),
        ]);
        let got: Vec<(u64, &str)> = rows.iter().map(|r| (r.created_at, r.id())).collect();
        assert_eq!(got, [(5, "0c"), (5, "aa"), (3, "ab"), (3, "bb")]);
    }
}
