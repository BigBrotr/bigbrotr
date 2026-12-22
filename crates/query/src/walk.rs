//! The reads of each path (docs/spec/api.md#read-paths, #budget). A path reads its locator newest first, a batch of
//! rows at a time, then the bodies of the batch on the key of `events`, one key range per locator row, with the whole
//! filter as an exact condition. A batch ends at a whole (`created_at`, id prefix) group (`LIMIT … WITH TIES`), and the
//! bodies of a batch are only those of its groups, so the batches are disjoint and their pages follow each other in
//! the order of the page: (`created_at` DESC, `id` ASC).
//!
//! Every statement on the record or a locator is estimated with `EXPLAIN ESTIMATE` before it runs, and the request is
//! refused with `422 query-too-broad` once the estimates pass the budget; the first estimate covers the whole range of
//! the locator that the filter asks, so a scan is refused before any read. ClickHouse holds the same limits on each
//! statement (`max_rows_to_read`, `max_execution_time`, each with the overflow mode `throw`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use bigbrotr_core::doc::{EventBody, ProblemField, Stored};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_store::pg::rows::marked_day::Locator;
use serde::Deserialize;

use crate::cursor::Key;
use crate::filter::{Filter, invalid};
use crate::{Budget, Estimate, Event, Plan, Query, ReadError};

/// The locator rows of one batch of a count.
pub(crate) const COUNT_BATCH: usize = 500;
/// The most key ranges in one read of `events`: 500 terms keep a statement near 60 KB, under the 256 KiB of
/// `max_query_size`.
const TERMS: usize = 500;
/// The settings of a locator read newest first, as `bb.feed` has them (migrations/clickhouse/0001_record.sql): with no
/// buffering and blocks of one granule, a read in key order stops near its last row, never reading the whole kind.
const IN_ORDER: &str = "SETTINGS read_in_order_use_buffering = 0, max_block_size = 1024";
/// The steps of `log_comment`: `query <plan> estimate` and `query <plan> read`.
const ESTIMATE: &str = "estimate";
const READ: &str = "read";
/// The most bytes of one form field of the engine (`http_max_field_value_size`, its default): the text of a statement
/// with parameters, and each parameter (docs/spec/api.md#query-core).
const FIELD_BYTES: usize = 131_072;
/// `FINAL` merges only inside a partition, as every view of a body does.
const FINAL: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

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
    pub(crate) fn event(self) -> Result<Event, ReadError> {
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
        Ok(Event {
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
    /// The first `d` tag value, `''` if none; `None` at `meta`, which keeps no tags.
    d: Option<String>,
}

/// A coordinate as a key (docs/spec/data.md#current-state): kind and pubkey (lower-case hex), and `d` for an
/// addressable kind.
type Coordinates = (u16, String, Option<String>);

/// The key of an asked coordinate.
fn coordinate(c: &Coordinate) -> Coordinates {
    let d = matches!(c.kind.class(), Some(KindClass::Addressable)).then(|| c.d.clone());
    (c.kind.0, hex::encode(c.pubkey.0), d)
}

impl Version {
    /// The coordinate of the version; none for an addressable version at `meta`, which keeps no `d`.
    fn coordinate(&self) -> Option<Coordinates> {
        match Kind(self.kind).class() {
            Some(KindClass::Addressable) => self
                .d
                .clone()
                .map(|d| (self.kind, self.pk.clone(), Some(d))),
            _ => Some((self.kind, self.pk.clone(), None)),
        }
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
        let Some(key) = v.coordinate() else { continue };
        // ids are lower-case hex of one length: their text order is their byte order
        let wins = |b: &Version| {
            (v.created_at, std::cmp::Reverse(&v.id)) > (b.created_at, std::cmp::Reverse(&b.id))
        };
        best.entry(key)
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
enum Member {
    /// The bodies whose (`created_at`, the first n bytes of the id) is a group of the batch.
    Prefix(usize),
    /// The bodies of these ids (lower-case hex), each read with the key range of its prefix.
    Ids(Vec<String>),
    /// The ids of the filter decide.
    Filter,
}

/// The reads of one request on one path, with the rows its estimates have taken from the budget.
pub(crate) struct Reads<'q> {
    q: &'q Query,
    plan: Plan,
    budget: Budget,
    /// The sum of the estimates of the statements so far.
    spent: u64,
    /// The addresses of the relay of the filter (the relay map), read once.
    relay: Vec<u32>,
    /// The end of the time of the budget.
    deadline: Instant,
}

/// The refusal of a path that this build does not read, or of a field it cannot answer; `None` for a path it reads.
pub(crate) fn refused(plan: Plan, f: &Filter, budget: Budget) -> Option<ReadError> {
    if f.search.is_some() {
        return Some(ReadError::InvalidFilter {
            status: 422,
            errors: vec![ProblemField::new(
                "search",
                "search is off on this installation: the text index comes with v0.9".to_owned(),
            )],
        });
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
        Plan::Arrival => Some(invalid(vec![ProblemField::new(
            "order",
            "arrival is not in this build: the arrival walk comes with by_arrival".to_owned(),
        )])),
        // The kinds of a window come from `kind_day`, a table of the statistics jobs: no path of this build answers a
        // filter with neither kinds nor authors nor a tag.
        Plan::Window | Plan::Search => Some(ReadError::QueryTooBroad {
            budget,
            estimate: None,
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

/// The fields that would narrow `f`, for a `422`.
fn fix(f: &Filter) -> Vec<&'static str> {
    let mut fix = Vec::new();
    if f.authors.is_empty() && f.ids.is_empty() && f.addresses.is_empty() {
        fix.push("add authors");
    }
    if f.kinds.is_empty() {
        fix.push("add kinds");
    }
    fix.push("narrow since/until");
    fix.push("use SQL for scans");
    fix
}

impl<'q> Reads<'q> {
    pub(crate) fn new(q: &'q Query, plan: Plan, budget: Budget) -> Reads<'q> {
        Reads {
            q,
            plan,
            budget,
            spent: 0,
            relay: Vec::new(),
            deadline: Instant::now() + budget.max_time,
        }
    }

    /// Gives `take` the bodies of `f` after `page` in page order, a batch at a time, until `take` answers false or
    /// the path has no more; a batch holds the bodies of at most `batch` locator groups.
    pub(crate) async fn walk<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        batch: usize,
        mut take: impl FnMut(Vec<T>) -> bool,
    ) -> Result<(), ReadError> {
        let batch = batch.clamp(1, TERMS);
        if f.relay.is_some() {
            self.relay = self.relay_addresses(f).await?;
        }
        match self.plan {
            Plan::EventsKey => self.direct(f, page, batch, &mut take).await,
            Plan::ByTime | Plan::ByAuthor | Plan::Tags => {
                self.located(f, page, batch, &mut take).await
            }
            Plan::IdIndex => {
                let rows = self.by_ids(f, page).await?;
                take(rows);
                Ok(())
            }
            Plan::Address => {
                let rows = self.by_addresses(f, page).await?;
                take(rows);
                Ok(())
            }
            Plan::RelaySightings => self.on_relay(f, page, batch, &mut take).await,
            // `refused` answered for these before the walk
            Plan::Window | Plan::Arrival | Plan::Search => Err(self.too_broad(f, None)),
        }
    }

    /// `authors` + `kinds`: the key of `events` itself, newest first.
    async fn direct<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        batch: usize,
        take: &mut impl FnMut(Vec<T>) -> bool,
    ) -> Result<(), ReadError> {
        let base = format!(
            "SELECT {} FROM bigbrotr.events AS e FINAL WHERE {}",
            T::COLUMNS,
            exact(f, page, self.plan)
        );
        let mut pos: Option<(u64, String)> = None;
        loop {
            let after = pos
                .as_ref()
                .map(|(at, id)| {
                    format!(" AND (e.created_at < {at} OR (e.created_at = {at} AND e.id > unhex('{id}')))")
                })
                .unwrap_or_default();
            // Not a read in key order: each statement reads the rest of the range, and each is estimated.
            let sql = format!("{base}{after} ORDER BY created_at DESC, id LIMIT {batch} {FINAL}");
            self.estimate(&sql, f).await?;
            let rows: Vec<T> = self.fetch(&sql, f).await?;
            let full = rows.len() == batch;
            pos = rows.last().map(|r| (r.created_at(), r.id().to_owned()));
            let rows = self.seen_on_relay(f, rows).await?;
            if !take(rows) || !full {
                return Ok(());
            }
        }
    }

    /// `by_time`, `by_author` or `tags`, newest first, then the bodies of each batch.
    async fn located<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        batch: usize,
        take: &mut impl FnMut(Vec<T>) -> bool,
    ) -> Result<(), ReadError> {
        let (locator, table, pk, id, bytes, keys) = match self.plan {
            Plan::ByTime => (
                Locator::ByTime,
                "by_time",
                "pk4",
                "id8",
                8,
                format!("kind IN ({})", join(&f.kinds)),
            ),
            Plan::ByAuthor => (
                Locator::ByAuthor,
                "by_author",
                "pk8",
                "id8",
                8,
                format!(
                    "pk8 IN ({})",
                    join(f.authors.iter().map(|a| unhex(&a.0[..8])))
                ),
            ),
            _ => {
                // The first tag of the filter is the locator; the others are conditions on the bodies.
                let (letter, _) = f
                    .tags
                    .iter()
                    .next()
                    .ok_or_else(|| self.too_broad(f, None))?;
                let kinds = if f.kinds.is_empty() {
                    String::new()
                } else {
                    format!(" AND kind IN ({})", join(&f.kinds))
                };
                (
                    Locator::Tags,
                    "tags",
                    "pk4",
                    "id4",
                    4,
                    format!(
                        "name = '{letter}' AND value IN {{{}:Array(String)}}{kinds}",
                        tag_param(*letter)
                    ),
                )
            }
        };
        // The marks first: a rebuild that ends between the two reads gives the rows, never a page that misses them.
        let days = self.q.marked(locator).await?;
        if !days.is_empty() {
            return Err(ReadError::IndexIncomplete {
                locator: locator.as_str(),
                days,
            });
        }
        let mut select = format!(
            "SELECT DISTINCT kind, created_at, lower(hex({pk})) AS pk, lower(hex({id})) AS idp \
             FROM bigbrotr.{table} WHERE {keys}{}",
            window(f, "created_at")
        );
        if let Some(k) = page {
            // The group of the cursor's id is read again: the bodies decide which of it come after the cursor.
            select.push_str(&format!(
                " AND (created_at < {at} OR (created_at = {at} AND {id} >= {}))",
                unhex(&k.id.0[..bytes]),
                at = k.at
            ));
        }
        self.estimate(&select, f).await?;
        let mut pos: Option<(u64, String)> = None;
        loop {
            let after = pos
                .as_ref()
                .map(|(at, idp)| {
                    format!(
                        " AND (created_at < {at} OR (created_at = {at} AND {id} > unhex('{idp}')))"
                    )
                })
                .unwrap_or_default();
            let locs: Vec<Loc> = self
                .fetch(
                    &format!(
                        "{select}{after} ORDER BY created_at DESC, {id} LIMIT {batch} WITH TIES {IN_ORDER}"
                    ),
                    f,
                )
                .await?;
            let Some(last) = locs.last() else {
                return Ok(());
            };
            pos = Some((last.created_at, last.idp.clone()));
            let full = locs.len() >= batch;
            let rows = self.bodies(f, page, &locs, &Member::Prefix(bytes)).await?;
            let rows = self.seen_on_relay(f, rows).await?;
            if !take(rows) || !full {
                return Ok(());
            }
        }
    }

    /// `ids`: their `id_index` rows, then their bodies; with `addresses` too, only the bodies that are the current
    /// version of an asked coordinate. A miss while a day of `id_index` is marked is `503 index-incomplete`: the
    /// record may hold the event.
    async fn by_ids<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Vec<T>, ReadError> {
        let days = self.q.marked(Locator::IdIndex).await?;
        let locs = self
            .id_index(f, f.ids.iter().map(|i| hex::encode(&i.0[..8])).collect())
            .await?;
        let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
        let missed = f
            .ids
            .iter()
            .any(|i| !found.contains(hex::encode(&i.0[..8]).as_str()));
        if missed && !days.is_empty() {
            return Err(ReadError::IndexIncomplete {
                locator: Locator::IdIndex.as_str(),
                days,
            });
        }
        let mut rows: Vec<T> = self.bodies(f, page, &locs, &Member::Filter).await?;
        if !f.addresses.is_empty() && !rows.is_empty() {
            // no key range of this path reads `addresses`, and no column holds "current": the winners decide
            let current: HashSet<String> = self
                .current_versions(f)
                .await?
                .into_iter()
                .map(|l| l.idp)
                .collect();
            rows.retain(|r| current.contains(r.id()));
        }
        self.seen_on_relay(f, rows).await
    }

    /// `addresses`: the current version of each coordinate, then the bodies of these winners under the whole filter.
    async fn by_addresses<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<Vec<T>, ReadError> {
        let current = self.current_versions(f).await?;
        let ids = current.iter().map(|l| l.idp.clone()).collect();
        let rows = self.bodies(f, page, &current, &Member::Ids(ids)).await?;
        self.seen_on_relay(f, rows).await
    }

    /// The key of the current version of each coordinate of `f.addresses`, its whole id as `idp`: the versions of
    /// each (kind, pubkey) from the key of `events`, the arrival of each version of an asked coordinate from the key
    /// of `sightings`, then the winner of each coordinate (docs/spec/data.md#current-state, future rule included). A
    /// few statements for any number of coordinates, each estimated and bounded as every read of the path.
    async fn current_versions(&mut self, f: &Filter) -> Result<Vec<Loc>, ReadError> {
        let mut pairs: Vec<(u16, String)> = f
            .addresses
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
                 if(e.level = 'meta', NULL, arrayFirst(t -> t[1] = 'd', e.tags)[2]) AS d \
                 FROM bigbrotr.events AS e FINAL WHERE {} {FINAL}",
                ranges.join(" OR ")
            );
            self.estimate(&sql, f).await?;
            versions.extend(self.fetch::<Version>(&sql, f).await?);
        }
        let asked: HashSet<Coordinates> = f.addresses.iter().map(coordinate).collect();
        versions.retain(|v| v.coordinate().is_some_and(|k| asked.contains(&k)));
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
        Ok(current(&versions, &arrivals)
            .into_iter()
            .map(|v| Loc {
                kind: v.kind,
                created_at: v.created_at,
                pk: prefix(&v.pk),
                idp: v.id.clone(),
            })
            .collect())
    }

    /// `relay`: its sightings newest first, then the `id_index` rows and the bodies of each batch.
    async fn on_relay<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        batch: usize,
        take: &mut impl FnMut(Vec<T>) -> bool,
    ) -> Result<(), ReadError> {
        let days = self.q.marked(Locator::IdIndex).await?;
        let mut select = format!(
            "SELECT DISTINCT created_at, lower(hex(id)) AS idp FROM bigbrotr.sightings WHERE relay IN ({}){}",
            join(&self.relay),
            window(f, "created_at")
        );
        if let Some(k) = page {
            select.push_str(&format!(
                " AND (created_at < {at} OR (created_at = {at} AND id > {}))",
                unhex(&k.id.0),
                at = k.at
            ));
        }
        self.estimate(&select, f).await?;
        let mut pos: Option<(u64, String)> = None;
        loop {
            let after = pos
                .as_ref()
                .map(|(at, idp)| {
                    format!(
                        " AND (created_at < {at} OR (created_at = {at} AND id > unhex('{idp}')))"
                    )
                })
                .unwrap_or_default();
            let seen: Vec<Seen> = self
                .fetch(
                    &format!(
                        "{select}{after} ORDER BY created_at DESC, id LIMIT {batch} {IN_ORDER}"
                    ),
                    f,
                )
                .await?;
            let Some(last) = seen.last() else {
                return Ok(());
            };
            pos = Some((last.created_at, last.idp.clone()));
            let full = seen.len() == batch;
            let prefixes: Vec<String> = seen.iter().map(|s| prefix(&s.idp)).collect();
            let locs = self.id_index(f, prefixes.clone()).await?;
            let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
            if !days.is_empty() && prefixes.iter().any(|p| !found.contains(p.as_str())) {
                return Err(ReadError::IndexIncomplete {
                    locator: Locator::IdIndex.as_str(),
                    days,
                });
            }
            let ids = seen.into_iter().map(|s| s.idp).collect();
            let rows = self.bodies(f, page, &locs, &Member::Ids(ids)).await?;
            if !take(rows) || !full {
                return Ok(());
            }
        }
    }

    /// The `id_index` rows of these id prefixes (16 hex characters each).
    async fn id_index(&mut self, f: &Filter, prefixes: Vec<String>) -> Result<Vec<Loc>, ReadError> {
        let list: Vec<String> = prefixes.iter().map(|p| format!("unhex('{p}')")).collect();
        let sql = format!(
            "SELECT DISTINCT kind, created_at, lower(hex(pk4)) AS pk, lower(hex(id8)) AS idp \
             FROM bigbrotr.id_index WHERE id8 IN ({})",
            list.join(", ")
        );
        self.estimate(&sql, f).await?;
        self.fetch(&sql, f).await
    }

    /// The bodies of the key ranges of `locs` that `member` takes and `f` holds, after `page`, in page order.
    async fn bodies<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        locs: &[Loc],
        member: &Member,
    ) -> Result<Vec<T>, ReadError> {
        let mut out: Vec<T> = Vec::new();
        for chunk in locs.chunks(TERMS) {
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
                    let groups: Vec<String> = chunk
                        .iter()
                        .map(|l| format!("({}, unhex('{}'))", l.created_at, l.idp))
                        .collect();
                    format!(
                        " AND (e.created_at, substring(e.id, 1, {n})) IN ({})",
                        groups.join(", ")
                    )
                }
                Member::Ids(ids) => {
                    // only the ids of this chunk: the text of a statement with parameters is one form field
                    let prefixes: HashSet<String> = chunk.iter().map(|l| prefix(&l.idp)).collect();
                    let ids: Vec<String> = ids
                        .iter()
                        .filter(|i| prefixes.contains(&prefix(i)))
                        .map(|i| format!("unhex('{i}')"))
                        .collect();
                    format!(" AND e.id IN ({})", ids.join(", "))
                }
                Member::Filter => String::new(),
            };
            let sql = format!(
                "SELECT {} FROM bigbrotr.events AS e FINAL WHERE ({}){member} AND {} \
                 ORDER BY created_at DESC, id {FINAL}",
                T::COLUMNS,
                terms.join(" OR "),
                exact(f, page, self.plan)
            );
            self.estimate(&sql, f).await?;
            out.extend(self.fetch::<T>(&sql, f).await?);
        }
        if locs.len() > TERMS {
            out.sort_by(|a, b| {
                b.created_at()
                    .cmp(&a.created_at())
                    .then_with(|| a.id().cmp(b.id()))
            });
        }
        Ok(out)
    }

    /// `rows` that were seen on the relay of `f` (any address of it), for a path that is not the relay's own.
    async fn seen_on_relay<T: Item>(
        &mut self,
        f: &Filter,
        rows: Vec<T>,
    ) -> Result<Vec<T>, ReadError> {
        if f.relay.is_none() || self.plan == Plan::RelaySightings || rows.is_empty() {
            return Ok(rows);
        }
        let keys: Vec<String> = rows
            .iter()
            .map(|r| format!("({}, unhex('{}'))", r.created_at(), r.id()))
            .collect();
        let sql = format!(
            "SELECT DISTINCT lower(hex(id)) FROM bigbrotr.sightings WHERE (created_at, id) IN ({}) AND relay IN ({})",
            keys.join(", "),
            join(&self.relay)
        );
        self.estimate(&sql, f).await?;
        let seen: HashSet<String> = self.fetch::<String>(&sql, f).await?.into_iter().collect();
        Ok(rows.into_iter().filter(|r| seen.contains(r.id())).collect())
    }

    /// The registry ids of every address of the relay of `f`: the addresses that the relay map counts as its
    /// canonical relay. A URL that the registry does not hold is `404`.
    async fn relay_addresses(&self, f: &Filter) -> Result<Vec<u32>, ReadError> {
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
            return Err(ReadError::NotFound { what: "relay" });
        }
        Ok(ids)
    }

    /// The time left to the request; none left is `422 query-too-broad`.
    fn remaining(&self, f: &Filter) -> Result<Duration, ReadError> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(self.too_broad(f, Some(self.spent)));
        }
        Ok(left)
    }

    /// Adds the estimate of `sql` to the request; past the budget, `422 query-too-broad`.
    async fn estimate(&mut self, sql: &str, f: &Filter) -> Result<(), ReadError> {
        let rows: Vec<(String, String, u64, u64, u64)> = self
            .fetch_as(&format!("EXPLAIN ESTIMATE {sql}"), f, ESTIMATE)
            .await?;
        let rows: u64 = rows.iter().map(|r| r.3).fold(0, u64::saturating_add);
        self.spent = self.spent.saturating_add(rows);
        if self.spent > self.budget.max_rows_to_read {
            return Err(self.too_broad(f, Some(self.spent)));
        }
        Ok(())
    }

    fn too_broad(&self, f: &Filter, rows: Option<u64>) -> ReadError {
        ReadError::QueryTooBroad {
            budget: self.budget,
            estimate: rows.map(|rows| Estimate {
                rows,
                plan: self.plan,
            }),
            fix: fix(f),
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
        // whole seconds, at least 1: 0 is no limit, and the profile of reader refuses it
        let seconds = self.remaining(f)?.as_secs_f64().ceil().max(1.0);
        let mut query = self
            .q
            .reader
            .query(&self.q.target.statement(sql))
            .with_setting("max_execution_time", format!("{seconds}"))
            .with_setting("timeout_overflow_mode", "throw")
            .with_setting(
                "log_comment",
                format!("query {} {step}", self.plan.as_str()),
            );
        if step == READ {
            // An estimate reads no row; with this limit the engine would refuse to plan a range over it.
            query = query
                .with_setting("max_rows_to_read", self.budget.max_rows_to_read.to_string())
                .with_setting("read_overflow_mode", "throw");
        }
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
        match query.fetch_all().await {
            Ok(rows) => Ok(rows),
            // TOO_MANY_ROWS, TIMEOUT_EXCEEDED: the hard limits of the budget
            Err(clickhouse::error::Error::BadResponse(text))
                if text.starts_with("Code: 158.") || text.starts_with("Code: 159.") =>
            {
                Err(self.too_broad(f, Some(self.spent)))
            }
            Err(source) => Err(ReadError::Store(bigbrotr_store::Error::ClickHouse {
                at: format!("read the path {} ({step})", self.plan.as_str()),
                source,
            })),
        }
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

    fn version(kind: u16, created_at: u64, id: u8, d: Option<&str>) -> Version {
        Version {
            kind,
            pk: "11".repeat(32),
            created_at,
            id: format!("{id:02x}").repeat(32),
            ins: 20_785,
            d: d.map(str::to_owned),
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
    // sighting or else the end of its insert day; an addressable coordinate takes only the versions of its `d`, so
    // never a `meta` version, and a replaceable one takes every version. Source of truth: the table of
    // docs/spec/data.md#current-state, applied by hand to the versions below.
    #[test]
    fn current_version() {
        // the end of the insert day 20785 (2026-11-28) is 1,795,910,400 s
        let end = 1_795_910_400;
        let versions = [
            version(0, end - 10, 1, Some("")),
            version(0, end - 10, 2, None),
            // from the future: more than a day after the end of its insert day, no sighting
            version(0, end + 86_401, 3, Some("")),
            // a day after its first sighting at most: competes, at the limit
            version(0, end + 200_000, 4, Some("")),
            version(30023, end - 5, 5, Some("a")),
            version(30023, end - 1, 6, None),
            version(30023, end - 2, 7, Some("b")),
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
                .filter(|v| v.coordinate() == Some(key.clone()))
                .cloned()
                .collect();
            let won = current(&of_c, arrivals);
            assert!(won.len() <= 1);
            won.first().map(|v| v.id[..2].to_owned())
        };
        assert_eq!(id(&arrivals, &coordinate(0, "")), Some("04".to_owned()));
        arrivals.remove(&"04".repeat(32));
        // with no sighting, 4 is from the future too; 1 and 2 tie, the lowest id wins, the meta version 2 counts
        assert_eq!(id(&arrivals, &coordinate(0, "")), Some("01".to_owned()));
        assert_eq!(
            id(&arrivals, &coordinate(30023, "a")),
            Some("05".to_owned())
        );
        assert_eq!(id(&arrivals, &coordinate(30023, "b")), None);
        assert_eq!(id(&arrivals, &coordinate(30023, "")), None);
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
            Some(ReadError::InvalidFilter {
                status: 400,
                errors,
            }) => {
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
}
