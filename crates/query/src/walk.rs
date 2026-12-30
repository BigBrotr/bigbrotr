//! The reads of each path (docs/spec/api.md#read-paths, #budget). A path that reads newest first walks its range of
//! `created_at` in slices (`slice`), a batch of rows at a time, then the bodies of the rows that the page lacks on the key
//! of `events`, one key range per locator row, with the whole filter as an exact condition. Such a part of a batch ends at
//! a whole (`created_at`, id prefix) group, and its bodies are only those of its groups, so the parts are disjoint and
//! their pages follow each other in the order of the page: (`created_at` DESC, `id` ASC).
//!
//! A read of a range is estimated with `EXPLAIN ESTIMATE` before it runs. A read by keys follows a part of a batch: a few
//! keys are bounded by their number (`is_small`), more of them are estimated, before one of those reads is made. The
//! estimates of the ranges and the rows that the engine read by keys count together, and what does not fit what is left of
//! the budget is refused with `422 query-too-broad`, but for a walk by arrival, which ends there and keeps its rows
//! (`arrival`). A page leaves a part of its budget for the marks of its items, read last (`marks`). ClickHouse holds the
//! same limits on each statement (`max_rows_to_read`, `max_execution_time`, each with the overflow mode `throw`), and the
//! memory of one query of its user.

mod arrival;
mod count;
mod estimate;
mod marks;
mod own;
mod seen;
mod served;
pub(crate) use count::Counted;
pub(crate) use estimate::SIGHTING_ROWS;
pub(crate) use served::json;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{EventBody, EventItem, Marks, ProblemField, SeenOn, Stored};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_store::locator::{Locator, Look};
use bigbrotr_store::lookup::Limit;
use serde::Deserialize;

use self::estimate::{Cost, of_keys};
pub(crate) use self::marks::Asked;
use self::marks::Versioned;
use crate::cursor::Key;
use crate::doors::USE_SQL;
use crate::filter::{Filter, coordinate_text, invalid};
use crate::party::Share;
use crate::plan::{self, BODY as OF_BODY, Path, SEEN as OF_SEEN, Table};
use crate::search::Question;
use crate::slice::{Slice, Slicer};
use crate::{Budget, Estimate, Plan, Query, ReadError, TooBroad};

/// The rows of one batch of a count, and of a statement of a sorted read after the first one of its request.
const BATCH: usize = 500;
/// The rows of one statement of a search, which costs the rows with the words in its months whatever its `LIMIT`
/// (docs/spec/api.md#search). A row takes about 60 bytes.
const FOUND: usize = 8_192;
/// The most rows of one statement of a list of ids, which wants up to a million: a row takes about 200 bytes with its
/// place in the walk, and serve holds those of a statement together.
const LISTED: usize = 20_000;
/// The most key ranges in one read of `events`: the longest page, one row more, and the row of its cursor again. A plain
/// statement of them has about 70 KB, and the longest one stays under `FIELD_BYTES`.
pub(crate) const TERMS: u16 = 502;
/// The most key ranges of one run in a read of `events` (`by_month`): neighbours in the key of the table. The engine holds
/// each range against each mark that the read keeps, so a read of 500 ranges in one condition takes more than twice the
/// time of five runs (docs/spec/api.md#arrival, "Cost").
const RUN: usize = 100;
/// The most rows of months that share a run (start value). The engine plans each run as a read of its own, which costs about
/// as much as it is to hold so many rows against the parts of a few other months. They also bound the text of a
/// statement: `TERMS` rows are in at most 53 runs, whatever their months.
const FEW: usize = 20;
/// The key of `events`: the rows with one key are the versions of one body, and the one with the highest `ver` stands.
const KEY: &str = "kind, pubkey, created_at, id";
/// Its columns beside the key that a page reads; the last one only for the words of a search.
const BODY: &str = "sig, tags, content, level, ins, search_text";
/// The settings of a locator read newest first, as `bb.feed` has them (migrations/clickhouse/views.sql): with no
/// buffering and blocks of one granule, a read in key order stops near its last row, never reading the whole kind. The
/// profile `bb_public` has them for the user who may set none (`Query::settings`).
const IN_ORDER: &str = "SETTINGS read_in_order_use_buffering = 0, max_block_size = 1024";
/// The most bytes of the events of a page, as JSON (start value, docs/spec/api.md#pagination): serve holds a page until
/// its client has read it.
const PAGE_BYTES: u64 = 1 << 20;
/// The bytes of an item beside its content and its tags, at most.
const ITEM_BYTES: u64 = 512;
/// The steps of `log_comment`: `query <plan> estimate` and `query <plan> read`.
const ESTIMATE: &str = "estimate";
const READ: &str = "read";
/// The most bytes of one form field of the engine (`http_max_field_value_size`, its default): the text of a statement
/// with parameters, and each parameter (docs/spec/api.md#query-core).
const FIELD_BYTES: usize = 131_072;
/// The query parameter of the `#p` that a filter has beside the keys of its party.
const AND_P: &str = "and_p";
/// `FINAL` merges only inside a partition, as every view of a body does.
const FINAL: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

/// A row of `events` with its sort key.
pub(crate) trait Item: clickhouse::RowOwned + clickhouse::RowRead {
    /// The columns of the row, read from `events AS e`.
    const COLUMNS: &'static str;
    /// Whether a statement ends at the bytes that it may give. Its rows are then the first ones, at least one.
    const IS_CUT: bool;
    fn created_at(&self) -> u64;
    /// Lower-case hex.
    fn id(&self) -> &str;
    /// Its bytes on a page.
    fn bytes(&self) -> u64;
    /// The rows that its statement found, also those behind the end.
    fn found(&self) -> u64;
    /// The version that it is of a replaceable or addressable event; `None` for a row that does not say it.
    fn version(&self) -> Option<Versioned<'_>> {
        None
    }

    /// The position of this row on its page.
    fn key(&self) -> Result<Key, ReadError> {
        Ok(Key {
            at: self.created_at(),
            id: event_id(self.id())?,
        })
    }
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
    /// The insert day.
    ins: u16,
    bytes: u64,
    found: u64,
}

/// What an item of a page has beside its body.
pub(crate) struct Beside {
    marks: Marks,
    /// With `with=relays` alone.
    relays: Option<Option<Vec<SeenOn>>>,
}

impl Item for Body {
    const COLUMNS: &'static str = "lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, \
        e.created_at AS created_at, e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content, \
        if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, toString(e.level) AS level, \
        e.ins AS ins, \
        length(toJSONString(e.content)) + length(toJSONString(e.tags)) AS bytes, count() OVER () AS found";
    const IS_CUT: bool = true;
    fn created_at(&self) -> u64 {
        self.created_at
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn bytes(&self) -> u64 {
        self.bytes.saturating_add(ITEM_BYTES)
    }
    fn found(&self) -> u64 {
        self.found
    }
    fn version(&self) -> Option<Versioned<'_>> {
        let d = || self.first_tag("d").unwrap_or_default();
        Versioned::new(self.kind, &self.pubkey, d, self.created_at, &self.id)
    }
}

impl Body {
    /// The item of a page: `lean` has no content, `meta` neither tags nor signature
    /// (docs/spec/api.md#conventions).
    pub(crate) fn item(
        self,
        beside: Beside,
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
            marks: beside.marks,
            arrived_ms,
            relays: beside.relays,
        })
    }

    /// The event of a row at the level `full`: as its author signed it.
    pub(crate) fn whole(self) -> EventBody {
        EventBody {
            id: self.id,
            pubkey: self.pubkey,
            created_at: self.created_at,
            kind: self.kind,
            tags: Some(self.tags),
            content: self.content,
            sig: self.sig,
        }
    }
}

/// The id of a body, for a count.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(crate) struct Id {
    id: String,
    created_at: u64,
    kind: u16,
}

impl Item for Id {
    const COLUMNS: &'static str =
        "lower(hex(e.id)) AS id, e.created_at AS created_at, e.kind AS kind";
    const IS_CUT: bool = false;
    fn created_at(&self) -> u64 {
        self.created_at
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn bytes(&self) -> u64 {
        0
    }
    fn found(&self) -> u64 {
        0
    }
}

/// The bodies of a batch that its page has room for.
struct Fetched<T> {
    /// In page order.
    rows: Vec<T>,
    /// The batch has more of them.
    is_cut: bool,
}

/// What the reads that follow a batch say of it.
struct Decided<T> {
    /// The bodies of the page.
    rows: Vec<T>,
    /// The position after what is decided; `None` when the page has no room for the first body.
    last: Option<Key>,
    /// The rows of the batch that were read.
    n: usize,
    /// They have more bodies than the page has room for.
    is_cut: bool,
}

impl<T: Item> Decided<T> {
    /// `groups`: the rows of the batch that `fetched` was read for.
    fn of(fetched: Fetched<T>, groups: &[Group]) -> Result<Decided<T>, ReadError> {
        let Fetched { rows, is_cut } = fetched;
        Ok(Decided {
            last: if is_cut {
                rows.last().map(Item::key).transpose()?
            } else {
                groups.last().map(end_of)
            },
            rows,
            n: groups.len(),
            is_cut,
        })
    }
}

/// A locator row: the key range of one body in `events`, and its group (`created_at`, id prefix).
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Deserialize)]
struct Loc {
    kind: u16,
    created_at: u64,
    /// A prefix of the pubkey, lower-case hex.
    pk: String,
    /// A prefix of the id, lower-case hex.
    idp: String,
}

impl Loc {
    /// Where its body is in `events`: the partition, then the key.
    fn place(&self) -> (Partition, u16, &str, u64) {
        let month = Partition::of(self.created_at);
        (month, self.kind, &self.pk, self.created_at)
    }
}

/// A sighting of the relay of a filter: the key of its body.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Seen {
    kind: u16,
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

/// The ids of a filter that no part of it has found: another part can have one, and an event that the reader does not get
/// is among them, as an id that no event has.
struct Unfound {
    ids: HashSet<EventId>,
    /// The looks at the locators before the reads that did not find them.
    looks: Vec<Look>,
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

    /// `competes`, with the arrivals by id.
    fn competes(&self, arrivals: &HashMap<String, i64>) -> bool {
        competes(self.created_at, self.ins, arrivals.get(&self.id).copied())
    }
}

/// The future rule: a version of the insert day `ins` competes when its `created_at` is at most a day after its arrival,
/// `min(first_seen)` of its sightings in ms, or the end of its insert day when it has none.
pub(crate) fn competes(created_at: u64, ins: u16, arrival: Option<i64>) -> bool {
    let arrival = arrival.unwrap_or((i64::from(ins) + 1) * DAY_MS);
    i128::from(created_at) * 1000 <= i128::from(arrival) + FUTURE_MS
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
        let wins = |b: &Version| (v.created_at, Reverse(&v.id)) > (b.created_at, Reverse(&b.id));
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

/// The rows of one table that hold conditions of a filter.
struct Rows {
    /// The table and its conditions, up to a range of `created_at`.
    from: String,
    /// The columns with the author and the id, or their prefixes; no author in `sightings`.
    pk: Option<&'static str>,
    id: &'static str,
    /// The bytes of the id that a row holds.
    bytes: usize,
    /// The key holds one value before `created_at`, or starts with it: the engine reads in key order.
    in_order: bool,
    /// The table is a locator, which can lack the row of an event.
    locator: Option<Locator>,
}

/// What a path reads newest first, for any range of `created_at` and from any position in it.
struct Source {
    main: Rows,
    /// Each set: the key of a row of the main table that must be in it, and its columns and rows.
    sets: Vec<(&'static str, &'static str, Rows)>,
    /// The locators of the path: a row that one lacks is an event that the walk misses.
    locators: Vec<Locator>,
}

/// The parts of a slice that a way in key order is estimated for, each the half of the one before it: the last one is as
/// long as the slice before.
const HALVES: usize = 5;
/// The most rows of a set of a page: the engine holds each in memory, about 270 bytes (measured on 26.8.73), and an
/// anonymous query has 1 GB at most.
const SET: u64 = 1_000_000;
/// The most rows that a slice out of key order has beside the granules of its ends (start value). Its statement sorts them,
/// and holds each in memory for its `DISTINCT`, about 200 bytes (measured on 26.8.73): a quarter of the budget of the
/// operator, 50 million, would be 10 GB.
const SORTED: u64 = 2_000_000;
/// The rows of one granule of `by_time`: what the place of one body costs in each part of the table.
const OF_TIME: u64 = 1_024;

/// What one request read for its page.
pub(crate) struct Read {
    pub(crate) items: Vec<EventItem>,
    /// `not_found` of docs/spec/api.md#res-events.
    pub(crate) not_found: Option<Vec<String>>,
    /// The position that `next` holds; `None` at the end.
    pub(crate) next: Option<Key>,
    /// The last position that a walk by arrival can reach now; `None` for a page by `created_at`.
    pub(crate) end: Option<Key>,
    /// What is known of the requests about its items; `None` with no item.
    pub(crate) marked: Option<Asked>,
    /// The path of the page.
    pub(crate) plan: Plan,
}

/// One request that reads newest first.
struct Walk<'w> {
    f: &'w Filter,
    ways: Vec<Way>,
    /// What each way costs down to `since`, before the first slice, the least first.
    rest: Vec<Cost>,
    /// What the slices cost so far.
    taken: u64,
    /// The way in key order that goes first, while there is another one.
    lazy: Option<usize>,
    /// The most rows of `events` that a statement of bodies reads: those of the kinds of the filter.
    kin: u64,
}

/// One path of a request.
struct Way {
    path: Path,
    source: Source,
    /// The most events that it leads to: each costs the reads of the open conditions.
    events: u64,
    is_read: bool,
    /// The fewest rows that one of its slices was estimated at: about those of the granules at the ends of each key value,
    /// which any slice has.
    ends: u64,
}

impl Way {
    /// Whether its main table is cut by months and has the rows of a time together: a read of it opens files in each part
    /// of each month of its range, and so does an estimate.
    fn is_of_months(&self) -> bool {
        matches!(self.path.main, Table::Sightings | Table::Text)
    }

    /// Whether a statement of `cost` would hold too many rows (`SORTED`).
    fn is_large(&self, cost: Cost) -> bool {
        let main = &self.source.main;
        let has_many = |rows: u64| rows.saturating_sub(self.ends) > SORTED;
        !main.in_order && main.is_distinct() && cost.rows.is_none_or(has_many)
    }
}

/// Where a walk goes on: after the id `after` in the second `at`, or at the end of that second (`None`: no end).
#[derive(Clone, Copy)]
struct Start {
    at: Option<u64>,
    after: Option<EventId>,
}

impl Start {
    /// After `page`, else at `until`.
    fn first(page: Option<Key>, until: Option<u64>) -> Start {
        let page = page.filter(|k| until.is_none_or(|until| k.at <= until));
        match page {
            // After the end of a slice (`end_of`). A search that starts in this second pays its whole month again: when the
            // month below then does not fit, the page has no event and the same `next`, for ever.
            Some(Key { at, id }) if at > 0 && id.0 == [0xff; 32] => Start::at(Some(at - 1)),
            page => page.map_or(Start::at(until), Start::after),
        }
    }

    fn at(at: Option<u64>) -> Start {
        Start { at, after: None }
    }

    fn after(key: Key) -> Start {
        Start {
            at: Some(key.at),
            after: Some(key.id),
        }
    }

    fn key(&self) -> Option<Key> {
        Some(Key {
            at: self.at?,
            id: self.after?,
        })
    }
}

impl Rows {
    /// The rows of `table` for `f`; `relay` are the addresses of its relay. A condition is written `column = value` for
    /// one value (`one_of`).
    fn of(table: Table, f: &Filter, relay: &[u32]) -> Rows {
        let kinds = of_kinds("kind", f);
        let authors = |column: &str, bytes: usize| {
            let mut all: Vec<String> = f.authors.iter().map(|a| unhex(&a.0[..bytes])).collect();
            all.sort();
            all.dedup();
            (!all.is_empty()).then(|| (one_of(column, &all), all.len() == 1))
        };
        let (table, key, other, pk, id, bytes, in_order, locator) = match table {
            Table::Text => {
                let key = Some("hasAllTokens(search_text, {tokens:Array(String)})".to_owned());
                let authors = authors("pubkey", 32).map(|(authors, _)| authors);
                let tags = (!f.tags.is_empty()).then(|| tagged(f, "tags"));
                let other = [kinds, authors, tags].into_iter().flatten();
                let other = other.collect::<Vec<_>>();
                let other = (!other.is_empty()).then(|| other.join(" AND "));
                let pk = Some("substring(pubkey, 1, 8)");
                ("events", key, other, pk, "id", 32, false, None)
            }
            Table::Events => {
                let (authors, is_one) = authors("pubkey", 32).unzip();
                let in_order = is_one == Some(true) && f.kinds.len() == 1;
                let key = [kinds, authors].into_iter().flatten().collect::<Vec<_>>();
                let tags = (!f.tags.is_empty()).then(|| tagged(f, "tags"));
                // prefixes, as a locator holds them: with whole keys the text of the read of 500 bodies is near `FIELD_BYTES`
                let (pk, id) = (Some("substring(pubkey, 1, 8)"), "substring(id, 1, 8)");
                let key = (!key.is_empty()).then(|| key.join(" AND "));
                ("events", key, tags, pk, id, 8, in_order, None)
            }
            Table::ByAuthor => {
                let (key, is_one) = authors("pk8", 8).unzip();
                let (in_order, locator) = (is_one == Some(true), Some(Locator::ByAuthor));
                (
                    "by_author",
                    key,
                    kinds,
                    Some("pk8"),
                    "id8",
                    8,
                    in_order,
                    locator,
                )
            }
            Table::Tags(letter) => {
                let param = format!("{{{}:Array(String)}}", tag_param(letter));
                let is_one = f.tags.get(&letter).is_some_and(|values| values.len() == 1);
                let value = if is_one {
                    format!("value = {param}[1]")
                } else {
                    format!("value IN {param}")
                };
                let key = Some(format!("name = '{letter}' AND {value}"));
                let authors = authors("pk4", 4).map(|(authors, _)| authors);
                let other = [kinds, authors].into_iter().flatten().collect::<Vec<_>>();
                let other = (!other.is_empty()).then(|| other.join(" AND "));
                let locator = Some(Locator::Tags);
                ("tags", key, other, Some("pk4"), "id4", 4, is_one, locator)
            }
            Table::ByTime => {
                let authors = authors("pk4", 4).map(|(authors, _)| authors);
                let (in_order, locator) = (f.kinds.len() == 1, Some(Locator::ByTime));
                (
                    "by_time",
                    kinds,
                    authors,
                    Some("pk4"),
                    "id8",
                    8,
                    in_order,
                    locator,
                )
            }
            Table::Sightings => {
                let key = Some(format!("relay IN ({})", join(relay)));
                ("sightings", key, kinds, None, "id", 32, true, None)
            }
        };
        // `by_time` with no kind: every kind, so also one that no table lists yet
        let all = [key, other].into_iter().flatten().collect::<Vec<_>>();
        let all = if all.is_empty() {
            "1".to_owned()
        } else {
            all.join(" AND ")
        };
        Rows {
            from: format!("FROM bigbrotr.{table} WHERE {all}"),
            pk,
            id,
            bytes,
            in_order,
            locator,
        }
    }
}

impl Rows {
    /// Whether the rows from `start` begin with those of the group of its id: they hold a prefix of it, and only the
    /// bodies show which of the group come after the whole id.
    fn reads_again(&self, start: &Start) -> bool {
        let rest = start.after.as_ref().map(|id| &id.0[self.bytes..]);
        rest.is_some_and(|rest| rest.iter().any(|b| *b != 0xff))
    }

    /// Whether a statement leaves out the rows that a merge has not joined yet. For `DISTINCT` the engine holds each key of
    /// the range in memory, 1 GB for about 5 million (measured on 26.8.73), and a word can be in more events of one month,
    /// so those of a search come twice up to a merge: `Batch::once`.
    fn is_distinct(&self) -> bool {
        self.bytes < 32 || self.pk.is_none()
    }

    /// The conditions of the range from `start` down to `from`.
    fn range(&self, from: u64, start: &Start) -> String {
        let mut sql = between(from, start.at);
        if let Some(Key { at, id }) = start.key() {
            let is = if self.reads_again(start) { ">=" } else { ">" };
            let head = unhex(&id.0[..self.bytes]);
            sql.push_str(&format!(
                " AND (created_at < {at} OR (created_at = {at} AND {} {is} {head}))",
                self.id
            ));
        }
        sql
    }
}

/// `` AND created_at >= … AND created_at <= …``, the end when there is one.
fn between(from: u64, to: Option<u64>) -> String {
    let to = to.map(|to| format!(" AND created_at <= {to}"));
    format!(" AND created_at >= {from}{}", to.unwrap_or_default())
}

impl Source {
    fn of(path: &Path, f: &Filter, relay: &[u32]) -> Source {
        let main = Rows::of(path.main, f, relay);
        // The kinds and the authors go in the first set only: a statement with those of 52 letters passes `FIELD_BYTES`.
        let tags = Filter {
            tags: f.tags.clone(),
            ..Filter::default()
        };
        let of_sets = path.sets.iter().enumerate().map(|(i, set)| {
            let is_whole = i == 0 || *set == Table::ByAuthor;
            (
                *set,
                Rows::of(*set, if is_whole { f } else { &tags }, relay),
            )
        });
        let of_sets: Vec<(Table, Rows)> = of_sets.collect();
        let locators = main.locator.into_iter();
        let locators = locators.chain(of_sets.iter().filter_map(|(_, set)| set.locator));
        let mut locators: Vec<Locator> = locators.collect();
        locators.dedup();
        let sets = of_sets
            .into_iter()
            .map(|(set, rows)| {
                let (key, columns) = match (path.main, set) {
                    (Table::Sightings, Table::Tags(_)) => (
                        "(created_at, toFixedString(substring(id, 1, 4), 4))",
                        "created_at, id4",
                    ),
                    (Table::Sightings, _) => (
                        "(created_at, toFixedString(substring(id, 1, 8), 8))",
                        "created_at, id8",
                    ),
                    (main, set) => {
                        let key = match main {
                            Table::ByTime => {
                                "(created_at, kind, pk4, toFixedString(substring(id8, 1, 4), 4))"
                            }
                            _ => "(created_at, kind, pk4, id4)",
                        };
                        let columns = match set {
                            Table::ByAuthor => {
                                "created_at, kind, toFixedString(substring(pk8, 1, 4), 4), \
                                 toFixedString(substring(id8, 1, 4), 4)"
                            }
                            _ => "created_at, kind, pk4, id4",
                        };
                        (key, columns)
                    }
                };
                (key, columns, rows)
            })
            .collect();
        Source {
            main,
            sets,
            locators,
        }
    }

    /// Whether a statement in key order stops near its last row: a set is read whole for each one.
    fn is_lazy(&self) -> bool {
        self.main.in_order && self.sets.is_empty()
    }

    /// The reads of its tables in `slice` from `start`, each on its own: the estimate of a statement does not count its
    /// sets.
    fn reads(&self, slice: &Slice, start: &Start) -> Vec<String> {
        let read = |rows: &Rows, start: &Start| {
            let range = rows.range(slice.from, start);
            format!("SELECT DISTINCT created_at {}{range}", rows.from)
        };
        let sets = self.sets.iter();
        let sets = sets.map(|(_, _, rows)| read(rows, &Start::at(start.at)));
        std::iter::once(read(&self.main, start))
            .chain(sets)
            .collect()
    }

    /// The rows of the main table in `slice` from `start` that are in each set: from `FROM` on.
    fn rows(&self, slice: &Slice, start: &Start) -> String {
        let mut sql = format!("{}{}", self.main.from, self.main.range(slice.from, start));
        let range = between(slice.from, start.at);
        for (key, columns, set) in &self.sets {
            sql.push_str(&format!(
                " AND {key} IN (SELECT {columns} {}{range})",
                set.from
            ));
        }
        sql
    }

    /// The newest `n` rows of that range, and the others of the last group of a prefix, with the `settings` of a read
    /// in key order.
    fn newest(&self, slice: &Slice, start: &Start, n: usize, settings: &str) -> String {
        let id = self.main.id;
        let position = match self.main.pk {
            Some(pk) => {
                format!("kind, created_at, lower(hex({pk})) AS pk, lower(hex({id})) AS idp")
            }
            None => format!("kind, created_at, lower(hex({id})) AS idp"),
        };
        let settings = if self.main.in_order { settings } else { "" };
        // Rows with whole ids have no ties, and with the word the engine reads far behind the last row of the page.
        let ties = if self.main.bytes < 32 {
            "WITH TIES"
        } else {
            ""
        };
        let distinct = if self.main.is_distinct() {
            "DISTINCT"
        } else {
            ""
        };
        format!(
            "SELECT {distinct} {position} {} ORDER BY created_at DESC, {id} LIMIT {n} {ties} {settings}",
            self.rows(slice, start)
        )
    }
}

/// The (`created_at`, id or id prefix in lower-case hex) of a row: the order of a walk.
type Group = (u64, String);

/// The rows of one statement of a walk.
enum Batch {
    Locs(Vec<Loc>),
    Seen(Vec<Seen>),
}

impl Batch {
    fn len(&self) -> usize {
        match self {
            Batch::Locs(rows) => rows.len(),
            Batch::Seen(rows) => rows.len(),
        }
    }

    /// Each row once: equal ones follow each other.
    fn once(self) -> Batch {
        match self {
            Batch::Locs(mut rows) => {
                rows.dedup();
                Batch::Locs(rows)
            }
            seen => seen,
        }
    }

    fn part(&self, of: Range<usize>) -> Batch {
        match self {
            Batch::Locs(rows) => Batch::Locs(rows[of].to_vec()),
            Batch::Seen(rows) => Batch::Seen(rows[of].to_vec()),
        }
    }

    fn groups(&self) -> Vec<Group> {
        match self {
            Batch::Locs(rows) => rows.iter().map(|l| (l.created_at, l.idp.clone())).collect(),
            Batch::Seen(rows) => rows.iter().map(|s| (s.created_at, s.idp.clone())).collect(),
        }
    }
}

/// How many of `rows`, about `n`, end at a whole group: a page goes on after one.
fn whole_groups<T>(rows: &[T], n: usize, is_one: impl Fn(&T, &T) -> bool) -> usize {
    let n = n.min(rows.len());
    let last = rows[..n].last();
    let more = rows[n..].iter();
    n + more
        .take_while(|row| last.is_some_and(|last| is_one(last, row)))
        .count()
}

/// The position after every id of a group.
fn end_of((at, id): &Group) -> Key {
    let mut end = [0xff; 32];
    // the columns are `lower(hex(...))` of at most 32 bytes
    let head = hex::decode(id).unwrap_or_default();
    end[..head.len()].copy_from_slice(&head);
    Key {
        at: *at,
        id: EventId(end),
    }
}

/// The reads of one request on one path, with the rows that they have taken from the budget.
pub(crate) struct Reads<'q> {
    q: &'q Query,
    /// The core that was asked: `q` is its core of `reader` while a part is read that only a party gets.
    asked: &'q Query,
    /// The path that is read or estimated now.
    plan: Plan,
    /// The path of the first slice.
    first: Option<Plan>,
    budget: Budget,
    /// The rows of the reads so far: the estimates of the ranges, and what the engine read by keys.
    spent: u64,
    /// Whether each read by keys has its estimate, since the engine refused one of a few keys (`makes_again`).
    estimates_all: bool,
    /// The rows and the time of the budget that the other reads of a page leave for the marks of its items.
    kept: (u64, Duration),
    /// The position that a walk by `created_at` has reached: each event of the filter up to it was given or is none.
    at: Option<Key>,
    /// The bytes of the bodies on the page.
    held: u64,
    /// The sightings on the page (`with=relays`).
    seen: usize,
    /// The position where the bytes ended a page by `created_at`.
    full: Option<Key>,
    /// The addresses of the relay of the filter (the relay map), read once.
    relay: Vec<u32>,
    /// What `current_versions` found, read once.
    current: Option<Vec<Current>>,
    /// What is known of the requests about the items so far.
    marked: Option<Asked>,
    /// The search of the filter.
    question: Option<Question>,
    /// Only what a relay serves (`served`).
    is_served: bool,
    /// The part of the filter that is read now, by the party of its events.
    share: Share,
    /// The ids of a filter of a relay that no part has found yet.
    unfound: Option<Unfound>,
    /// The most bytes of the events of a page.
    page_bytes: u64,
    /// The end of the time of the budget.
    deadline: Instant,
}

/// The refusal of tag values that no statement takes.
pub(crate) fn refused(f: &Filter) -> Option<ReadError> {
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
    (!long.is_empty()).then(|| invalid(long))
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

/// What narrows `f`, for a `422` of a page by `created_at` or of a count, and for a page that is empty at its budget. Every id and every coordinate is looked up before
/// another field drops a row, so only fewer of them cost less.
pub(crate) fn fix(f: &Filter) -> Vec<String> {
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
fn fewer(main: Table, f: &Filter) -> Vec<String> {
    let mut fields = Vec::new();
    if matches!(main, Table::Events | Table::ByAuthor) && f.authors.len() > 1 {
        fields.push("fewer authors".to_owned());
    }
    if matches!(main, Table::Events | Table::ByTime) && f.kinds.len() > 1 {
        fields.push("fewer kinds".to_owned());
    }
    if let Table::Tags(letter) = main
        && f.tags.get(&letter).is_some_and(|values| values.len() > 1)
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
    pub(crate) fn new(
        q: &'q Query,
        plan: Plan,
        budget: Budget,
        question: Option<Question>,
    ) -> Reads<'q> {
        Reads {
            q,
            asked: q,
            plan,
            first: None,
            budget,
            spent: 0,
            estimates_all: false,
            kept: (0, Duration::ZERO),
            at: None,
            held: 0,
            seen: 0,
            full: None,
            relay: Vec::new(),
            current: None,
            marked: None,
            question,
            is_served: false,
            share: Share::Open,
            unfound: None,
            page_bytes: PAGE_BYTES,
            deadline: Instant::now() + budget.max_time,
        }
    }

    /// The same with this limit for the bytes of a page.
    #[must_use]
    pub(crate) fn of_bytes(self, page_bytes: u64) -> Self {
        Reads { page_bytes, ..self }
    }

    /// The page of `f` after `page`, newest first, on `path` or on the cheapest ones. A request that a limit of its budget
    /// ends keeps what it has once its position moved, and `next` goes on from there, as after a page that its bytes
    /// ended.
    pub(crate) async fn by_created_at(
        mut self,
        f: &Filter,
        page: Option<Key>,
        path: Option<Path>,
    ) -> Result<Read, ReadError> {
        let limit = usize::from(f.limit);
        self.keep_for_items();
        let (mut rows, mut next) = self.bodies_of_page(f, page, path).await?;
        let shown: HashSet<&str> = rows.iter().map(|b| b.id.as_str()).collect();
        let is_whole = limit > 0 && page.is_none() && self.full.is_none();
        let absent = if is_whole && f.is_of_ids_alone() {
            // The walk read all of them, and proved each miss: an event that arrives now is no part of this page.
            Some(Absent {
                ids: not_in(&f.ids, &shown).copied().collect(),
                ..Absent::default()
            })
        } else {
            self.absent(f, &shown).await?
        };
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        let beside = self.beside(f, &rows.iter().collect::<Vec<_>>()).await?;
        // What the items have beside their bodies used its part: what is left of it is for the count below.
        self.kept = (0, Duration::ZERO);
        if has_more || beside.len() < rows.len() {
            rows.truncate(beside.len());
            next = rows.last().map(Body::key).transpose()?;
        }
        let items = rows.into_iter().zip(beside);
        let items = items.map(|(body, beside)| body.item(beside, None));
        let items: Vec<EventItem> = items.collect::<Result<_, _>>()?;
        let plan = self.first.unwrap_or(self.plan);
        let not_found = self.not_found(Some(f), absent, &items).await?;
        Ok(Read {
            not_found,
            items,
            next,
            end: None,
            marked: self.marked,
            plan,
        })
    }

    /// The bodies of the page of `f` after `page`, with one more where it has one, and the position where a limit of the
    /// budget or the bytes ended the page.
    async fn bodies_of_page(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        path: Option<Path>,
    ) -> Result<(Vec<Body>, Option<Key>), ReadError> {
        let mut rows = Vec::new();
        if f.limit == 0 {
            return Ok((rows, None));
        }
        // one row more than the page shows whether a next page is there
        let want = Some(usize::from(f.limit) + 1);
        let walk = self.walk(f, page, path, want, |more| rows.extend(more));
        let next = match walk.await {
            Err(ReadError::QueryTooBroad { .. }) if self.at.is_some() => self.at,
            walked => {
                walked?;
                self.full
            }
        };
        Ok((rows, next))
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
                    fits: None,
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
    /// not hold every stored event: an id is then missed, not absent. So is one that is being stored, but in a walk by
    /// arrival, whose `f` is `None`: its next page has it.
    async fn not_found(
        &self,
        f: Option<&Filter>,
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
            let ids: Vec<String> = ids.iter().map(|id| id.chars().take(16).collect()).collect();
            match f {
                Some(f) => self.lacks(before, &ids, f).await?,
                None => self.q.missed(before).await?,
            }
        }
        Ok(Some([ids, absent.coordinates].concat()))
    }

    /// Gives `take` the bodies of `f` after `page` in page order, until it has `want` of them or no more is there.
    async fn walk<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        path: Option<Path>,
        want: Option<usize>,
        mut take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        self.find_relay(f).await?;
        match plan::fixed(f) {
            Some(Plan::IdIndex) => take(self.by_ids(f, page).await?),
            Some(Plan::Address) => take(self.by_coordinates(f, page).await?),
            // `by_arrival` reads it
            Some(_) => return Err(self.too_broad(TooBroad::NoPath, fix(f))),
            None => {
                let paths = path.map_or_else(|| self.paths(f), |path| vec![path]);
                match self.newest_first(f, page, paths, want, &mut take).await {
                    // More rows of one month hold the words than a request may read: such a word is soon met by time.
                    Err(ReadError::QueryTooBroad { .. })
                        if f.search.is_some() && self.spent == 0 && self.share == Share::Open =>
                    {
                        self.first = None;
                        let paths = plan::paths_of_fields(f);
                        let from = self.at.or(page);
                        self.newest_first(f, from, paths, want, take).await?;
                    }
                    walked => walked?,
                }
            }
        }
        Ok(())
    }

    /// The paths of a walk of `f`. A party reads by its keys alone, and the words of a search on the bodies that they lead
    /// to: the text index would read the events of others too.
    fn paths(&self, f: &Filter) -> Vec<Path> {
        if self.share == Share::Open {
            return plan::paths(f);
        }
        let mut paths = plan::paths_of_fields(f);
        paths.retain(|path| self.share.leads(path));
        paths
    }

    /// Those of `paths` that read `f` now, and a look at each locator. A read of an incomplete locator lacks events and
    /// does not show it, so a path with one is left out, and with no other it is `503 index-incomplete`: here, before the
    /// first read, and in `missed`, after the last one, when a rebuild began meanwhile. The sightings of a relay show an
    /// event that `by_time` lacks, so there only the miss of an event is (`decide`).
    async fn ways(
        &self,
        f: &Filter,
        paths: Vec<Path>,
    ) -> Result<(Vec<Way>, Vec<(Locator, Look)>), ReadError> {
        let mut looks: Vec<(Locator, Look)> = Vec::new();
        let mut ways = Vec::new();
        for path in paths {
            let source = Source::of(&path, f, &self.relay);
            for locator in &source.locators {
                if looks.iter().all(|(of, _)| of != locator) {
                    looks.push((*locator, self.q.look(*locator).await?));
                }
            }
            ways.push(Way {
                path,
                source,
                events: u64::MAX,
                is_read: false,
                ends: u64::MAX,
            });
        }
        let look = |locator: &Locator| looks.iter().find(|(of, _)| of == locator);
        let lacks = |way: &Way| {
            let mut looks = way.source.locators.iter().filter_map(look);
            looks.find_map(|(_, look)| look.complete().err())
        };
        if let Some(e) = ways.iter().map(lacks).reduce(|a, b| a.and(b)).flatten() {
            return Err(e.into());
        }
        ways.retain(|way| lacks(way).is_none());
        Ok((ways, looks))
    }

    /// `503 index-incomplete` unless the reads of `locators` since `looks` met whole ones.
    async fn missed(
        &self,
        looks: &[(Locator, Look)],
        locators: &[Locator],
    ) -> Result<(), ReadError> {
        for (_, look) in looks.iter().filter(|(of, _)| locators.contains(of)) {
            self.q.missed(look).await?;
        }
        Ok(())
    }

    /// A walk of `f` by `paths`.
    async fn newest_first<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        paths: Vec<Path>,
        want: Option<usize>,
        take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        let (ways, looks) = self.ways(f, paths).await?;
        let mut w = Walk {
            f,
            ways,
            rest: Vec::new(),
            taken: 0,
            lazy: None,
            kin: u64::MAX,
        };
        let walked = self.slices(&mut w, page, want, take).await;
        if let Ok(()) | Err(ReadError::QueryTooBroad { .. }) = walked {
            let read = w.ways.iter().filter(|way| way.is_read);
            let read = read.flat_map(|way| way.source.locators.iter().copied());
            self.missed(&looks, &read.collect::<Vec<_>>()).await?;
        }
        walked
    }

    /// The range of `w` in slices, each in one or more statements, and the reads that follow the rows of a statement.
    async fn slices<T: Item>(
        &mut self,
        w: &mut Walk<'_>,
        page: Option<Key>,
        want: Option<usize>,
        mut take: impl FnMut(Vec<T>),
    ) -> Result<(), ReadError> {
        let f = w.f;
        let by_words = w.ways.iter().any(|way| way.path.main == Table::Text);
        let slicer = match w.ways.iter().any(Way::is_of_months) {
            _ if by_words => Slicer::of_months,
            true => Slicer::of_cut,
            false => Slicer::new,
        };
        let mut slicer = slicer(f.since, now(), self.budget.max_rows_to_read);
        let mut start = Start::first(page, f.until);
        // The rows of the next statement that none before it gave, and those of them that are decided together.
        let mut n = want.unwrap_or(BATCH).min(LISTED);
        // and the row of the cursor again; more keys can be longer than the text that the engine takes
        let mut part = (n + 1).min(TERMS.into());
        let mut have = 0;
        let mut index = None;
        'slices: while slicer.reaches(start.at) {
            let (way, slice, estimate) = self.slice(w, &mut slicer, &start).await?;
            let way = &mut w.ways[way];
            way.is_read = true;
            self.plan = way.path.main.plan();
            self.first.get_or_insert(self.plan);
            if way.path.main == Table::Sightings && index.is_none() {
                index = Some(self.q.look(Locator::ByTime).await?);
            }
            // Whether rows of the slice can be left: with an estimate of 0 no granule can hold one.
            let mut more = estimate > 0;
            let before = have;
            while more {
                let n_rows = if by_words {
                    FOUND
                } else {
                    n + usize::from(way.source.main.reads_again(&start))
                };
                let sql = way
                    .source
                    .newest(&slice, &start, n_rows, self.q.settings(IN_ORDER));
                let batch = match way.path.main {
                    Table::Sightings => Batch::Seen(self.fetch(&sql, f).await?),
                    _ => Batch::Locs(self.fetch(&sql, f).await?),
                };
                let is_full = batch.len() >= n_rows;
                let batch = batch.once();
                let groups = batch.groups();
                if groups.is_empty() {
                    break;
                }
                let after = start.key();
                let mut decided = 0;
                // The position after the rows that are decided, and whether the slice can have more.
                let (last, has_more) = loop {
                    // A body costs more than the row that leads to it, so of the rows of a longer statement only those
                    // are decided that the page lacks.
                    let of = decided..decided + whole_groups(&groups[decided..], part, Group::eq);
                    let of = (&batch.part(of.clone()), &groups[of]);
                    let mut read = self.decide(f, way, after, index.as_ref(), of).await;
                    if read.as_ref().is_err_and(|e| self.makes_again(e)) {
                        read = self.decide(f, way, after, index.as_ref(), of).await;
                    }
                    let Decided {
                        rows,
                        last,
                        n: read,
                        is_cut,
                    } = read?;
                    have += rows.len();
                    part = want.map_or(BATCH, |want| {
                        // an eighth more, for a row that gives no event
                        let lacks = want.saturating_sub(have);
                        let more = lacks.saturating_add(lacks / 8 + 1).min(TERMS.into());
                        match rows.len() * 2 < read {
                            true => more.max((read * 2).min(BATCH)),
                            false => more,
                        }
                    });
                    self.held += rows.iter().map(Item::bytes).sum::<u64>();
                    take(rows);
                    self.at = last.or(self.at);
                    if want.is_some_and(|want| have >= want) {
                        return Ok(());
                    }
                    if is_cut && have > 0 {
                        self.full = self.at;
                        return Ok(());
                    }
                    decided += read;
                    if is_cut || decided == groups.len() {
                        break (last, is_cut || is_full);
                    }
                };
                more = has_more;
                // For a rare match the next statement is longer. A sorted one costs its range whatever its rows; one in
                // key order costs its rows, so it grows by steps.
                n = if way.source.is_lazy() { n * 2 } else { BATCH }.min(BATCH);
                n = want.map_or(n, |want| n.max(want.saturating_sub(have)).min(LISTED));
                if let (true, Some(last)) = (more, last) {
                    start = Start::after(last);
                    // A sorted read reads its whole range with each statement, so each is a slice of its own.
                    if !way.source.is_lazy() {
                        continue 'slices;
                    }
                }
            }
            self.at = Some(end_of(&(slice.from, String::new())));
            let lacks = want.unwrap_or(usize::MAX).saturating_sub(have);
            match slicer.below(&slice, Slicer::is_near(have - before, lacks)) {
                Some(top) => start = Start::at(Some(top)),
                None => break,
            }
        }
        Ok(())
    }

    /// The slice that the walk reads now from `start`, the way that reads it for the fewest rows, and its estimate, which
    /// is counted (docs/spec/api.md#read-paths, "Slices"); `422` when a slice of one second does not fit.
    ///
    /// No path is the best one before the walk knows how far its page goes: one costs a granule for each value of the
    /// filter however short the slice, another the rows of the range. So a way in key order goes first, up to the cost of
    /// the best way of the whole range; each other slice is read by its cheapest way, and the rest by the cheapest way of
    /// the rest once a slice costs half of that: together about twice the best path.
    async fn slice(
        &mut self,
        w: &mut Walk<'_>,
        slicer: &mut Slicer,
        start: &Start,
    ) -> Result<(usize, Slice, u64), ReadError> {
        let whole = slicer.whole(start.at);
        let mut slice = slicer.next(start.at);
        let is_long = whole.from < slice.from;
        let is_asked = w.ways.iter().any(|way| !way.is_of_months());
        if slicer.is_new() && is_long && is_asked {
            self.rest(w, &whole, start).await?;
            self.count_events(w, &whole, start).await?;
            // a way that leads to no event shows that the range has none
            let none = |c: &&Cost| w.ways[c.way].events == 0;
            if let Some(cost) = w.rest.iter().find(none).copied() {
                let cost = Cost {
                    rows: Some(0),
                    ..cost
                };
                return Ok(self.take(w, slicer, whole, cost));
            }
            // In key order the engine stops near the last row of the page, so such a way goes first; but of a way of months
            // only the slices are asked, so it cannot be compared with one here.
            let is_known = !w.ways.iter().any(Way::is_of_months);
            let is_lazy = |c: &&Cost| w.ways[c.way].source.is_lazy();
            let lazy = w.rest.iter().find(is_lazy).copied().filter(|_| is_known);
            w.lazy = lazy.map(|c| c.way).filter(|_| w.ways.len() > 1);
            let fits = |rows| slicer.fits(&whole, rows) && self.has_room(rows);
            let near = lazy.filter(|c| c.is_near(w.rest[0]) && c.rows.is_some_and(fits));
            if let Some(cost) = near {
                return Ok(self.take(w, slicer, whole, cost));
            }
        }
        if let Some(way) = w.lazy {
            // Its slices cost no more together than the best way of the whole range, which goes on after them.
            let left = w.rest[0].all.saturating_sub(w.taken);
            let mut range = Some(slice);
            for _ in 0..HALVES {
                let Some(of) = range else { break };
                let cost = self.cost(w, way, &of, start, &mut HashMap::new()).await?;
                let fits = |rows| slicer.fits(&of, rows) && self.has_room(rows);
                if cost.all <= left && cost.rows.is_some_and(fits) {
                    return Ok(self.take(w, slicer, of, cost));
                }
                range = slicer.halved(&of);
            }
            w.lazy = None;
        }
        let mut halved = false;
        let cost = loop {
            let costs = self.costs(w, &slice, start, |_| true).await?;
            let fits = |c: &&Cost| {
                let fits = |rows| slicer.fits(&slice, rows) && self.has_room(rows);
                c.rows.is_some_and(fits)
            };
            for cost in &costs {
                let way = &mut w.ways[cost.way];
                way.ends = way.ends.min(cost.rows.unwrap_or(u64::MAX));
            }
            let least = costs[0];
            let is_large = slicer.is_long(&slice) && w.ways[least.way].is_large(least);
            let half = slicer.halved(&slice);
            let half = half.filter(|_| is_large || !fits(&&least));
            // The second that the best way does not read: any other one that does.
            let fitting = costs.iter().find(fits).copied();
            match (half, fitting) {
                (Some(half), _) => slice = half,
                (None, Some(cost)) => break cost,
                (None, None) => {
                    let main = w.ways[least.way].path.main;
                    self.plan = main.plan();
                    return Err(self.over(least.rows, fewer(main, w.f)));
                }
            }
            halved = true;
        };
        if let (Some(rest), true) = (w.rest.first().copied(), is_long && !halved) {
            // The estimate of the rest is from the first slice: what is left of it can cost less now.
            let mut left = Cost {
                all: rest.all.saturating_sub(w.taken),
                ..rest
            };
            if left.is_near(cost) && !slicer.is_new() {
                left = self
                    .cost(w, rest.way, &whole, start, &mut HashMap::new())
                    .await?;
            }
            let fits = |rows| slicer.takes_rest(rows) && self.has_room(rows);
            let is_large = w.ways[left.way].is_large(left);
            if left.is_near(cost) && left.rows.is_some_and(fits) && !is_large {
                return Ok(self.take(w, slicer, whole, left));
            }
        }
        let (slice, cost) = match halved {
            true => (slice, cost),
            false => self.longest(w, slicer, start, slice, cost).await?,
        };
        Ok(self.take(w, slicer, slice, cost))
    }

    /// Counts the slice that is read now.
    fn take(
        &mut self,
        w: &mut Walk<'_>,
        slicer: &mut Slicer,
        slice: Slice,
        cost: Cost,
    ) -> (usize, Slice, u64) {
        let rows = cost.rows.unwrap_or(0);
        self.spent += rows;
        w.taken = w.taken.saturating_add(cost.all);
        slicer.take(&slice, rows);
        (cost.way, slice, rows)
    }

    /// Makes every read that follows the rows of `batch` (their `by_time` rows, their bodies, the sightings of the
    /// bodies for a `relay` condition), for as many of the rows as fit: the bodies that `f` holds.
    async fn decide<T: Item>(
        &mut self,
        f: &Filter,
        way: &Way,
        after: Option<Key>,
        index: Option<&Look>,
        (batch, groups): (&Batch, &[Group]),
    ) -> Result<Decided<T>, ReadError> {
        let room = self.room();
        match batch {
            Batch::Locs(locs) => {
                let member = Member::Prefix(way.source.main.bytes);
                let words = self.words(f, way.path.main == Table::Text);
                let relay = self.relay.clone();
                let has_open_relay = way.path.has_open_relay;
                let seen = |n, run| has_open_relay.then(|| sightings(&relay, &groups[..n], run));
                let of_seen = if has_open_relay { OF_SEEN } else { 0 };
                let bodies = |locs: &[Loc], run: usize| {
                    body_reads::<T>(f, after, &words, (locs, run), &member, room)
                };
                // both fit before one of them is made: the sightings alone could leave no room for the first body
                let (n, run) = self
                    .fitting(
                        f,
                        groups,
                        (RUN, of_keys(groups.len(), OF_BODY + of_seen)),
                        |n, run| {
                            bodies(&locs[..n], run)
                                .into_iter()
                                .chain(seen(n, run))
                                .collect()
                        },
                    )
                    .await?;
                // the relay can have few of the events of another field: it is asked before their bodies
                let seen: Option<HashSet<String>> = match seen(n, run) {
                    Some(sql) => Some(self.read::<String>(&sql, f).await?.into_iter().collect()),
                    None => None,
                };
                let hex = 2 * way.source.main.bytes;
                let prefixes: Option<HashSet<&str>> = (seen.as_ref())
                    .map(|seen| seen.iter().map(|id| &id[..hex.min(id.len())]).collect());
                let has_body =
                    |l: &&Loc| (prefixes.as_ref()).is_none_or(|p| p.contains(l.idp.as_str()));
                let wanted: Vec<Loc> = locs[..n].iter().filter(has_body).cloned().collect();
                let fetched: Fetched<T> = self.fetch_bodies(f, &bodies(&wanted, run), room).await?;
                let mut decided = Decided::of(fetched, &groups[..n])?;
                // two ids can have the bytes that a locator holds, and the relay had one of them
                if let Some(seen) = &seen {
                    decided.rows.retain(|row| seen.contains(row.id()));
                }
                decided.rows = self.standing(f, decided.rows).await?;
                Ok(decided)
            }
            Batch::Seen(seen) => {
                let ids: Vec<String> = seen.iter().map(|s| s.idp.clone()).collect();
                let prefixes: Vec<String> = ids.iter().map(|id| prefix(id)).collect();
                let (n, _) = self
                    .fitting(
                        f,
                        groups,
                        (TERMS.into(), of_keys(groups.len(), OF_TIME)),
                        |n, _| vec![by_time(&seen[..n])],
                    )
                    .await?;
                let locs: Vec<Loc> = self.read(&by_time(&seen[..n]), f).await?;
                let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
                if let Some(before) = index
                    && prefixes[..n].iter().any(|p| !found.contains(p.as_str()))
                {
                    self.q.missed(before).await?;
                }
                let words = self.words(f, false);
                let bodies = |n: usize, run: usize| {
                    let of: HashSet<&str> = prefixes[..n].iter().map(String::as_str).collect();
                    let locs: Vec<Loc> = locs
                        .iter()
                        .filter(|l| of.contains(l.idp.as_str()))
                        .cloned()
                        .collect();
                    let member = Member::Ids(&ids[..n]);
                    body_reads::<T>(f, after, &words, (&locs, run), &member, room)
                };
                let (n, run) = self
                    .fitting(f, &groups[..n], (RUN, of_keys(n, OF_BODY)), bodies)
                    .await?;
                let fetched = self.fetch_bodies(f, &bodies(n, run), room).await?;
                let mut decided = Decided::of(fetched, &groups[..n])?;
                decided.rows = self.standing(f, decided.rows).await?;
                Ok(decided)
            }
        }
    }

    /// How many of the first rows of `groups` have following reads (`reads`, for the first n rows, in runs of `run`
    /// neighbours; `TERMS`: one for a month) that fit what is left of the budget together, and the length of their
    /// runs. They read by keys, which take `rows` rows of one part for all of `groups`: so a few need no estimate
    /// (`is_small`), and all count when they are made (`read`). A granule is read once for each run that has a row
    /// there: where the runs do not fit, the rows of a month are one run, and the sightings are read by the ids of the
    /// rows (`sightings`). While that does not fit, the first half of the rows, up to the end of a group; then `422`.
    async fn fitting(
        &mut self,
        f: &Filter,
        groups: &[Group],
        (mut run, rows): (usize, u64),
        reads: impl Fn(usize, usize) -> Vec<String>,
    ) -> Result<(usize, usize), ReadError> {
        let mut asked = groups.len();
        if self.is_small(rows) {
            return Ok((asked, run));
        }
        loop {
            let mut n = asked;
            while n < groups.len() && groups[n] == groups[n - 1] {
                n += 1;
            }
            // `None`: over the row limit of the user
            let mut sum = Some(0u64);
            let sent = reads(n, run);
            for sql in &sent {
                let rows = self.estimated(sql, f).await?;
                sum = sum.zip(rows).map(|(a, b)| a.saturating_add(b));
                if !sum.is_some_and(|s| self.has_room(s)) {
                    break;
                }
            }
            if sum.is_some_and(|sum| self.has_room(sum)) {
                return Ok((n, run));
            }
            if run < TERMS.into() {
                run = TERMS.into();
                // the same text has the same estimate: no month with more rows than a run, and no sightings
                if reads(n, run) != sent {
                    continue;
                }
            }
            if asked <= 1 {
                return Err(self.over(sum, fix(f)));
            }
            asked /= 2;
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
        let locs = match self.is_served {
            true => self.served_locs(f).await?,
            false => self.all_locs(f).await?,
        };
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
        self.expect_seen(f, &rows).await?;
        let rows = self.seen_on_relay(f, rows).await?;
        self.standing(f, rows).await
    }

    /// The `id_index` rows of the ids of `f`.
    async fn locs(&mut self, f: &Filter) -> Result<Vec<Loc>, ReadError> {
        let prefixes: Vec<String> = f.ids.iter().map(|i| hex::encode(&i.0[..8])).collect();
        let sql = [id_index(&prefixes)];
        self.expect(&sql, f, of_keys(prefixes.len(), OF_BODY))
            .await?;
        self.read(&sql[0], f).await
    }

    /// The same, when none of the ids can be missing from the locator alone.
    async fn all_locs(&mut self, f: &Filter) -> Result<Vec<Loc>, ReadError> {
        let before = self.q.look(Locator::IdIndex).await?;
        let locs = self.locs(f).await?;
        let found: HashSet<&str> = locs.iter().map(|l| l.idp.as_str()).collect();
        let ids = f.ids.iter().map(|i| hex::encode(&i.0[..8]));
        let missed: Vec<String> = ids.filter(|id| !found.contains(id.as_str())).collect();
        if !missed.is_empty() {
            self.lacks(&before, &missed, f).await?;
        }
        Ok(locs)
    }

    /// `503 index-incomplete` unless the record has no event of `ids`, the first 8 bytes of each in hex, which the reads
    /// since the look `before` missed.
    async fn lacks(&self, before: &Look, ids: &[String], f: &Filter) -> Result<(), ReadError> {
        let ids: Vec<String> = ids.iter().map(|id| format!("unhex('{id}')")).collect();
        let sql = before.unfinished(&format!("id8 IN ({})", ids.join(", ")));
        let found = self.fetch::<bool>(&sql, f).await?.contains(&true);
        let later = self.q.look_again(before.locator).await?;
        Ok(before.proves_absence(&later, found)?)
    }

    /// Those that the part `f` of a relay's filter can give. The others are not found, as an id that no event has: no body
    /// is read for them, and `none_missed` judges them together with it. A party finds its events under its own key: in
    /// `id_index` an id of others would take a granule more where the event is there.
    async fn served_locs(&mut self, f: &Filter) -> Result<Vec<Loc>, ReadError> {
        let (locator, partition, (rows, bytes)) = match self.share {
            Share::Open => {
                let ids: Vec<String> = f.ids.iter().map(|id| hex::encode(&id.0[..8])).collect();
                let authors: Vec<String> = f.authors.iter().map(|a| unhex(&a.0[..4])).collect();
                let authors = (!authors.is_empty()).then(|| one_of("pk4", &authors));
                let conditions = [of_kinds("kind", f), authors].into_iter().flatten();
                let conditions: String = conditions.map(|c| format!(" AND {c}")).collect();
                (Locator::IdIndex, 0, (id_index(&ids) + &conditions, 8))
            }
            Share::Signed => (Locator::ByAuthor, 1, own_locs(Table::ByAuthor, f)),
            Share::Addressed { .. } => (Locator::Tags, 1, own_locs(Table::Tags('p'), f)),
        };
        let look = self.q.look(locator).await?;
        // `reader` has no policy that closes the other partition
        let sql = [format!("{rows} AND restricted = {partition}")];
        let locs: Vec<Loc> = if locator == Locator::IdIndex {
            self.expect(&sql, f, of_keys(f.ids.len(), OF_BODY)).await?;
            self.read(&sql[0], f).await?
        } else {
            self.estimate(&sql[0], f).await?;
            self.fetch(&sql[0], f).await?
        };
        let unfound = self.unfound.get_or_insert_with(|| Unfound {
            ids: f.ids.iter().copied().collect(),
            looks: Vec::new(),
        });
        let found: HashSet<&str> = locs.iter().map(|loc| loc.idp.as_str()).collect();
        let is_found = |id: &EventId| found.contains(hex::encode(&id.0[..bytes]).as_str());
        unfound.ids.retain(|id| !is_found(id));
        unfound.looks.push(look);
        Ok(locs)
    }

    /// `503 index-incomplete` when an id was found in no part of the filter, unless the locators show that no event has it.
    async fn none_missed(&self) -> Result<(), ReadError> {
        if let Some(unfound) = self.unfound.as_ref().filter(|u| !u.ids.is_empty()) {
            for look in &unfound.looks {
                self.q.missed(look).await?;
            }
        }
        Ok(())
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
        self.expect_seen(f, &rows).await?;
        self.seen_on_relay(f, rows).await
    }

    /// The current version of each coordinate of `f`: the versions of
    /// each (kind, pubkey) from the key of `events`, the arrival of each version of an asked coordinate from the key
    /// of `sightings`, then the winner of each coordinate (docs/spec/data.md#current-state, future rule included). A
    /// few statements for any number of coordinates, each bounded as every read of the path.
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
        for chunk in pairs.chunks(usize::from(TERMS)) {
            let ranges: Vec<String> = chunk
                .iter()
                .map(|(kind, pk)| format!("(e.kind = {kind} AND e.pubkey = unhex('{pk}'))"))
                .collect();
            let sql = format!(
                "SELECT e.kind AS kind, lower(hex(e.pubkey)) AS pk, e.created_at AS created_at, \
                 lower(hex(e.id)) AS id, e.ins AS ins, \
                 arrayFirst(t -> t[1] = 'd', e.tags)[2] AS d \
                 FROM bigbrotr.events AS e FINAL WHERE {} {}",
                ranges.join(" OR "),
                self.q.settings(FINAL)
            );
            self.estimate(&sql, f).await?;
            versions.extend(self.fetch::<Version>(&sql, f).await?);
        }
        let asked: HashSet<Coordinates> = f.coordinates.iter().map(coordinate).collect();
        versions.retain(|v| asked.contains(&v.coordinate()));
        let mut arrivals: HashMap<String, i64> = HashMap::new();
        for chunk in versions.chunks(usize::from(TERMS)) {
            let keys: Vec<String> = chunk
                .iter()
                .map(|v| format!("({}, unhex('{}'))", v.created_at, v.id))
                .collect();
            let sql = format!(
                "SELECT lower(hex(id)), toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings \
                 WHERE (created_at, id) IN ({}) GROUP BY id",
                keys.join(", ")
            );
            let sql = [sql];
            self.expect(&sql, f, of_keys(chunk.len(), OF_SEEN)).await?;
            arrivals.extend(self.read::<(String, i64)>(&sql[0], f).await?);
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

    /// The bytes that the page has left.
    fn room(&self) -> u64 {
        self.page_bytes.saturating_sub(self.held)
    }

    /// The bodies of the key ranges of `locs` that `member` takes and `f` holds, after `page`, in page order, up to the
    /// bytes of the page (`full`).
    async fn bodies<T: Item>(
        &mut self,
        f: &Filter,
        page: Option<Key>,
        locs: &[Loc],
        member: &Member<'_>,
    ) -> Result<Vec<T>, ReadError> {
        let room = self.room();
        let words = self.words(f, false);
        let reads = body_reads::<T>(f, page, &words, (locs, RUN), member, room);
        self.expect(&reads, f, of_keys(locs.len(), OF_BODY)).await?;
        let Fetched { rows, is_cut } = self.fetch_bodies(f, &reads, room).await?;
        if is_cut {
            self.full = rows.last().map(Item::key).transpose()?;
        }
        Ok(rows)
    }

    /// The conditions on a body that are not of the fields of `f`: its search, its level and its party; `found`: the index has found its id by the words. An id
    /// fixes the content, so a body that the index has found is a match, but for a phrase, and as long as it is stored with
    /// its content: a row that a merge has not replaced yet is in the index too.
    fn words(&self, f: &Filter, found: bool) -> String {
        let of = self.question.as_ref().filter(|_| f.search.is_some());
        if of.is_none() && !self.is_served {
            return String::new();
        }
        let of = of.map(|q| q.conditions(found)).unwrap_or_default();
        let mut all = vec!["e.level = 'full'".to_owned()];
        all.extend(of);
        if let Share::Addressed { not_by, and_p } = &self.share {
            let keys = not_by.keys().iter().map(|key| unhex(&key.0));
            all.push(format!("e.pubkey NOT IN ({})", join(keys)));
            if and_p.is_some() {
                all.push(has_tag('p', AND_P, "e.tags"));
            }
        }
        all.iter().map(|c| format!(" AND {c}")).collect()
    }

    /// The rows of `reads`, statements of `body_reads` for `room` that were let through, in page order: the first ones
    /// that `room` holds. A page with no body yet takes one of any size.
    async fn fetch_bodies<T: Item>(
        &mut self,
        f: &Filter,
        reads: &[String],
        room: u64,
    ) -> Result<Fetched<T>, ReadError> {
        let mut rows: Vec<T> = Vec::new();
        // Behind the last row of a statement that found more, the others have rows that come too early.
        let mut end: Option<(Reverse<u64>, String)> = None;
        for sql in reads {
            let of: Vec<T> = self.read(sql, f).await?;
            if let Some(last) = last_with_room(&of) {
                let last = (Reverse(last.created_at()), last.id().to_owned());
                end = Some(end.map_or(last.clone(), |end| end.min(last)));
            }
            rows.extend(of);
        }
        let mut rows = in_page_order(rows);
        if let Some((at, id)) = &end {
            rows.retain(|r| (Reverse(r.created_at()), r.id()) <= (*at, id.as_str()));
        }
        let (all, mut sum) = (rows.len(), 0u64);
        let fits = |r: &&T| {
            sum = sum.saturating_add(r.bytes());
            sum <= room
        };
        let n = rows.iter().take_while(fits).count();
        rows.truncate(n.max(usize::from(self.held == 0)));
        Ok(Fetched {
            is_cut: end.is_some() || rows.len() < all,
            rows,
        })
    }

    /// Whether `rows` are filtered by `seen_on_relay`: a `relay` condition on a path that is not the relay's own.
    fn relay_is_condition(&self, f: &Filter) -> bool {
        f.relay.is_some() && self.plan != Plan::RelaySightings
    }

    /// Lets the read of `seen_on_relay` for `rows` through.
    async fn expect_seen<T: Item>(&mut self, f: &Filter, rows: &[T]) -> Result<(), ReadError> {
        if self.relay_is_condition(f) && !rows.is_empty() {
            let sql = [sightings(&self.relay, &keys(rows), RUN)];
            self.expect(&sql, f, of_keys(rows.len(), OF_SEEN)).await?;
        }
        Ok(())
    }

    /// `rows` that were seen on the relay of `f` (any address of it), for a path that is not the relay's own. The
    /// caller has let this read through.
    async fn seen_on_relay<T: Item>(
        &mut self,
        f: &Filter,
        rows: Vec<T>,
    ) -> Result<Vec<T>, ReadError> {
        if !self.relay_is_condition(f) || rows.is_empty() {
            return Ok(rows);
        }
        let sql = sightings(&self.relay, &keys(&rows), RUN);
        let seen: HashSet<String> = self.read::<String>(&sql, f).await?.into_iter().collect();
        Ok(rows.into_iter().filter(|r| seen.contains(r.id())).collect())
    }

    /// Finds the relay of `f`, once for a request.
    async fn find_relay(&mut self, f: &Filter) -> Result<(), ReadError> {
        if let Some(url) = &f.relay
            && self.relay.is_empty()
        {
            self.relay = self.relay_addresses(f, url).await?;
        }
        Ok(())
    }

    /// The registry ids of every address of the relay `url` of `f`: the addresses that the relay map counts as its
    /// canonical relay. A URL that the registry does not hold is `404`, which says whether it waits for its first check,
    /// and so is one whose secret path the core hides.
    async fn relay_addresses(&self, f: &Filter, url: &RelayUrl) -> Result<Vec<u32>, ReadError> {
        let unknown = || Err(ReadError::NoRelay { url: url.clone() });
        if self.q.hides_paths && url.secret_path() {
            return unknown();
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
            return self.q.known(unknown()).await;
        }
        Ok(ids)
    }

    /// The time left to the request; none left is `422 query-too-broad`.
    fn remaining(&self, f: &Filter) -> Result<Duration, ReadError> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        let left = left.saturating_sub(self.kept.1);
        if left.is_zero() {
            return Err(self.too_broad(TooBroad::Time(Some(self.rows(self.spent))), fix(f)));
        }
        Ok(left)
    }

    /// Whether `rows` more fit the budget of the request, beside what it keeps for the marks.
    fn has_room(&self, rows: u64) -> bool {
        self.spent.saturating_add(rows) <= self.budget.max_rows_to_read - self.kept.0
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
            fits: None,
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
        Ok(self.fetch_as(sql, f, READ).await?.0)
    }

    /// `fetch` of a read by keys that was let through (`fitting`, `expect`). It counts with the rows that the engine read
    /// for it.
    async fn read<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &mut self,
        sql: &str,
        f: &Filter,
    ) -> Result<Vec<T>, ReadError> {
        let (rows, read) = self.fetch_as(sql, f, READ).await?;
        self.spent = self.spent.saturating_add(read);
        Ok(rows)
    }

    /// Whether the reads that `e` ended are made again. The engine counted more rows for a few keys than they are taken
    /// for (`is_small`), as in a month whose merges are far behind: from now on each read by keys has its estimate, which
    /// cuts the rows to those that fit.
    fn makes_again(&mut self, e: &ReadError) -> bool {
        let is_over = matches!(
            e,
            ReadError::QueryTooBroad {
                cause: TooBroad::RowLimit(Some(_)),
                ..
            }
        );
        is_over && !std::mem::replace(&mut self.estimates_all, true)
    }

    /// The rows of `sql`, as the user of the query core, under the limits of the budget, and those that the engine read for
    /// them. The values of the tags and the relay URL go as query parameters, never into the text. A limit that ClickHouse
    /// reached is `422`.
    async fn fetch_as<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        f: &Filter,
        step: &str,
    ) -> Result<(Vec<T>, u64), ReadError> {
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
        if let Share::Addressed {
            and_p: Some(values),
            ..
        } = &self.share
            && uses(AND_P)
        {
            query = query.param(AND_P, values);
        }
        if let (Some(relay), true) = (&f.relay, uses("relay")) {
            query = query.param("relay", relay.as_str());
        }
        if let Some(q) = &self.question {
            for (name, list) in [
                ("tokens", &q.tokens),
                ("phrases", &q.phrases),
                ("runs", &q.runs),
            ] {
                if uses(name) {
                    query = query.param(name, list);
                }
            }
        }
        // The profile of `reader_public` gives each statement the time of a whole request.
        let answer = tokio::time::timeout(left, query.fetch_counted()).await;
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

/// The read of the `by_time` rows of these sightings: the newest events of a relay are neighbours there, and anywhere in
/// `id_index`.
fn by_time(seen: &[Seen]) -> String {
    let key = |s: &Seen| {
        format!(
            "({}, {}, unhex('{}'))",
            s.kind,
            s.created_at,
            prefix(&s.idp)
        )
    };
    format!(
        "SELECT DISTINCT kind, created_at, lower(hex(pk4)) AS pk, lower(hex(id8)) AS idp \
         FROM bigbrotr.by_time WHERE (kind, created_at, id8) IN ({})",
        join(seen.iter().map(key))
    )
}

/// The read of the rows of `table` with an id of the filter `f` of a party, and how many bytes of an id they hold.
fn own_locs(table: Table, f: &Filter) -> (String, usize) {
    let rows = Rows::of(table, f, &[]);
    let heads = f.ids.iter().map(|id| unhex(&id.0[..rows.bytes]));
    let sql = format!(
        "SELECT DISTINCT kind, created_at, lower(hex({})) AS pk, lower(hex({})) AS idp {}{} AND {} IN ({})",
        rows.pk.unwrap_or(rows.id),
        rows.id,
        rows.from,
        between(f.since.unwrap_or(0), f.until),
        rows.id,
        join(heads)
    );
    (sql, rows.bytes)
}

/// The rows of `events AS e` that stand, of the `runs`: each the `PREWHERE` and the `WHERE` of a read of its own. Their
/// conditions are on the key, so each version of a body is there, and the highest one is the row of the table after every
/// merge: `FINAL` gives the same, in twice the time. The engine reads those of the columns that the outer statement names.
fn standing_of(runs: impl Iterator<Item = String>) -> String {
    let read = |run| format!("SELECT {KEY}, {BODY}, ver FROM bigbrotr.events AS e {run}");
    let runs: Vec<String> = runs.map(read).collect();
    format!(
        "(SELECT {KEY}, {BODY} FROM ({}) ORDER BY {KEY}, ver DESC LIMIT 1 BY {KEY})",
        runs.join(" UNION ALL ")
    )
}

/// The runs of `rows`, which are in the order of their months: up to `run` neighbours each, of one partition of `events`.
/// Partitions with few rows share one, up to `FEW` rows. The engine holds every row of a run against every part with the
/// time of one of them, so a long run over many months costs each of its rows in the parts of all of them.
fn by_month<T>(rows: &[T], run: usize, at: impl Fn(&T) -> u64) -> Vec<&[T]> {
    let mut runs = Vec::new();
    // `n` rows of `rest` are of partitions that are complete and in no run yet
    let (mut rest, mut n) = (rows, 0);
    for month in rows.chunk_by(|a, b| Partition::of(at(a)) == Partition::of(at(b))) {
        if n + month.len() > FEW {
            let (few, others) = rest.split_at(n);
            runs.extend(few.chunks(run));
            (rest, n) = (others, 0);
        }
        n += month.len();
    }
    runs.extend(rest.chunks(run));
    runs
}

/// The statement of the bodies of `runs` (`standing_of`) with the conditions `cond`: the first ones that `room` holds, at
/// least one. `ids`: a list of the first 8 bytes of their ids, whose order they have: those that share them stay together, for
/// a position by arrival is behind such a group; `None`: they have the order of a page by `created_at`.
fn bodies_of<T: Item>(
    runs: impl Iterator<Item = String>,
    cond: &str,
    ids: Option<String>,
    room: u64,
) -> String {
    let place = ids.map(|ids| format!("WITH indexOf([{ids}], substring(e.id, 1, 8)) AS place "));
    let (by, order) = match place {
        Some(_) => ("place", "place, id"),
        None => ("e.created_at DESC, e.id", "created_at DESC, id"),
    };
    let cut = if T::IS_CUT {
        format!(
            " WINDOW w AS (ORDER BY {by}) \
             QUALIFY sum(bytes + {ITEM_BYTES}) OVER w <= {room} OR rank() OVER w = 1"
        )
    } else {
        String::new()
    };
    format!(
        "{}SELECT {} FROM {} AS e WHERE {cond}{cut} ORDER BY {order}",
        place.unwrap_or_default(),
        T::COLUMNS,
        standing_of(runs)
    )
}

/// The reads of the bodies of the key ranges of `locs` that `member` takes and `f` holds, after `page`: a statement
/// for each `TERMS` rows, in page order inside it, which reads the ranges in runs of up to `run`. `words`: the condition of
/// its search (`Reads::words`).
fn body_reads<T: Item>(
    f: &Filter,
    page: Option<Key>,
    words: &str,
    (locs, run): (&[Loc], usize),
    member: &Member<'_>,
    room: u64,
) -> Vec<String> {
    let cond = format!("{}{words}", exact(f, page));
    locs.chunks(usize::from(TERMS))
        .map(|locs| bodies_of::<T>(runs_of(locs, run, member).into_iter(), &cond, None, room))
        .collect()
}

/// The runs of a statement of bodies (`standing_of`) that read the key ranges of `locs` which `member` takes, up to `run`
/// of them each (`by_month`).
fn runs_of(locs: &[Loc], run: usize, member: &Member<'_>) -> Vec<String> {
    let rows = |run: &[&Loc]| {
        let terms: Vec<String> = run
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
                let groups = run
                    .iter()
                    .map(|l| format!("({}, unhex('{}'))", l.created_at, l.idp));
                format!(
                    "PREWHERE (e.created_at, substring(e.id, 1, {n})) IN ({}) ",
                    join(groups)
                )
            }
            Member::Ids(ids) => {
                // only the ids of this run: the text of a statement with parameters is one form field
                let prefixes: HashSet<String> = run.iter().map(|l| prefix(&l.idp)).collect();
                let ids = ids
                    .iter()
                    .filter(|i| prefixes.contains(&prefix(i)))
                    .map(|i| format!("unhex('{i}')"));
                format!("PREWHERE e.id IN ({}) ", join(ids))
            }
            Member::Filter => String::new(),
        };
        format!("{member}WHERE {}", terms.join(" OR "))
    };
    let mut locs: Vec<&Loc> = locs.iter().collect();
    locs.sort_by(|a, b| a.place().cmp(&b.place()));
    let runs = by_month(&locs, run, |l| l.created_at);
    runs.into_iter().map(rows).collect()
}

/// The last one of `rows`, all that a statement of `bodies_of` gives, when it found others that have no room.
fn last_with_room<T: Item>(rows: &[T]) -> Option<&T> {
    let n = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    rows.last().filter(|last| last.found() > n)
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

/// The read of the ids among `keys`, whole ones or prefixes of one length, that a relay of `relays` gave. The key of
/// `sightings` starts with (`created_at`, `id`): of a prefix the seconds alone find the granules, on an ordinary second as few
/// as its own range does. The engine compares each range with its index: 300 of them take 5 times the CPU (measured). But
/// anyone can write a million events into a second, so with a `run` of `TERMS`, where the first form does not fit
/// (`Reads::fitting`), each prefix has its range, in runs by month.
fn sightings(relays: &[u32], keys: &[Group], run: usize) -> String {
    let relays = join(relays);
    let bytes = keys.first().map_or(32, |(_, id)| id.len() / 2);
    if bytes < 32 && run == usize::from(TERMS) {
        let mut keys: Vec<&Group> = keys.iter().collect();
        keys.sort_unstable();
        let range =
            |(at, id): &&Group| format!("created_at = {at} AND startsWith(id, unhex('{id}'))");
        let read = |run: &[&Group]| {
            let ranges: Vec<String> = run.iter().map(range).collect();
            let ranges = ranges.join(" OR ");
            format!("SELECT id FROM bigbrotr.sightings WHERE ({ranges}) AND relay IN ({relays})")
        };
        let runs = by_month(&keys, RUN, |(at, _)| *at).into_iter().map(read);
        let runs: Vec<String> = runs.collect();
        return format!(
            "SELECT DISTINCT lower(hex(id)) FROM ({})",
            runs.join(" UNION ALL ")
        );
    }
    let pairs = join(keys.iter().map(|(at, id)| format!("({at}, unhex('{id}'))")));
    let range = if bytes == 32 {
        format!("(created_at, id) IN ({pairs})")
    } else {
        let seconds = join(keys.iter().map(|(at, _)| at));
        format!(
            "created_at IN ({seconds}) AND (created_at, substring(id, 1, {bytes})) IN ({pairs})"
        )
    };
    format!(
        "SELECT DISTINCT lower(hex(id)) FROM bigbrotr.sightings WHERE {range} AND relay IN ({relays})"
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

/// The condition of the kinds of `f` on `column`.
fn of_kinds(column: &str, f: &Filter) -> Option<String> {
    if f.without_restricted {
        let kinds = join(RESTRICTED.iter().map(|kind| kind.0));
        return Some(format!("{column} NOT IN ({kinds})"));
    }
    (!f.kinds.is_empty()).then(|| one_of(column, &f.kinds))
}

/// The conditions of `f` on a body of `events AS e`, and the position after `page`: exact, so a key range that holds
/// more than the filter gives only its bodies.
///
/// A list goes as a query parameter where no key range reads it: the text of a statement with parameters is a form
/// field of at most `FIELD_BYTES`, and 1,000 ids and 1,000 authors as literals pass it.
fn exact(f: &Filter, page: Option<Key>) -> String {
    let mut c = vec!["1".to_owned()];
    if !f.ids.is_empty() {
        c.push("has({ids:Array(String)}, lower(hex(e.id)))".to_owned());
    }
    if !f.authors.is_empty() {
        c.push("has({authors:Array(String)}, lower(hex(e.pubkey)))".to_owned());
    }
    c.extend(of_kinds("e.kind", f));
    let window = window(f, "e.created_at");
    if let Some(w) = window.strip_prefix(" AND ") {
        c.push(w.to_owned());
    }
    if !f.tags.is_empty() {
        c.push(tagged(f, "e.tags"));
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

/// The condition of the tags of `f` on the tags of a body, `column`. NIP-01: a tag whose name is the letter and whose
/// first value is one of the values; a tag with no value is no match, as the `tags` locator holds none.
fn tagged(f: &Filter, column: &str) -> String {
    let of = f.tags.keys();
    let of = of.map(|letter| has_tag(*letter, &tag_param(*letter), column));
    of.collect::<Vec<_>>().join(" AND ")
}

/// A tag `letter` whose value is one of the query parameter `values`.
fn has_tag(letter: char, values: &str, column: &str) -> String {
    format!(
        "arrayExists(t -> length(t) >= 2 AND t[1] = '{letter}' AND has({{{values}:Array(String)}}, t[2]), {column})"
    )
}

/// The second of now.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
        assert!(refused(&fits).is_none());
        let long = tagged((0..1_000).map(|i| format!("{i:0200}")).collect());
        match refused(&long) {
            Some(ReadError::InvalidFilter { errors }) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].field, "#t");
            }
            other => panic!("{other:?}"),
        }
        // at the limit and one byte over
        let one = |n: usize| tagged(vec!["x".repeat(n)]);
        assert!(refused(&one(FIELD_BYTES - 4)).is_none());
        assert!(refused(&one(FIELD_BYTES - 3)).is_some());
    }

    // Property: a refused slice names fewer values of each field of the key of its path that has several, in place of
    // a field to add, and with one value the fields to add; a field that is no part of the key is not named. Source of
    // truth: docs/spec/api.md#read-paths ("A short page, and the refusal") and the keys of the read path table.
    #[test]
    fn fewer_values() {
        let author = |i: u8| bigbrotr_core::PubKey([i; 32]);
        let f = Filter {
            authors: vec![author(1), author(2)],
            kinds: vec![1, 7],
            ..tagged(vec!["a".to_owned(), "b".to_owned()])
        };
        let sql = "use SQL for scans";
        for (main, expected) in [
            (Table::Events, vec!["fewer authors", "fewer kinds", sql]),
            (Table::ByAuthor, vec!["fewer authors", sql]),
            (Table::Tags('t'), vec!["fewer #t values", sql]),
            (Table::ByTime, vec!["fewer kinds", sql]),
        ] {
            assert_eq!(fewer(main, &f), expected, "{main:?}");
        }
        let one = Filter {
            kinds: vec![1],
            ..Filter::default()
        };
        let narrow = "narrow since/until";
        assert_eq!(fewer(Table::ByTime, &one), ["add authors", narrow, sql]);
        assert_eq!(
            fewer(Table::ByTime, &Filter::default()),
            ["add authors", "add kinds", narrow, sql]
        );
    }

    // Property: a run that holds more than `FEW` rows has those of one partition of `events` alone, and `run` at most; the
    // runs together are the rows in their order, with the first and the last second of a month and both ends of `created_at`
    // on their own side. Source of truth: docs/spec/data.md#conventions (`mon(created_at)`), and the times of `date -u`.
    #[test]
    fn a_long_run_is_in_one_month() {
        let (y2020, feb, y2040) = (1_577_836_800, 1_580_515_200, 2_208_988_800);
        let times = |at: u64, n: usize| vec![at; n];
        let runs = |months: &[Vec<u64>], run: usize| -> Vec<Vec<u64>> {
            let rows = months.concat();
            let runs = by_month(&rows, run, |at| *at);
            runs.into_iter().map(<[u64]>::to_vec).collect()
        };
        let edges = [
            [times(0, 15), times(y2020 - 1, 15)].concat(),
            [times(y2020, 15), times(feb - 1, 15)].concat(),
            times(feb, 30),
            times(y2040 - 1, 30),
            [times(y2040, 15), times(u64::MAX, 15)].concat(),
        ];
        assert_eq!(runs(&edges, 30), edges);
        let halves = runs(&edges, 20);
        assert!(halves.iter().map(Vec::len).eq([20, 10].repeat(5)));
        assert_eq!(halves.concat(), edges.concat());

        // months with few rows: 20 rows together at most, and none of a month with more
        let few = [
            times(0, 1),
            times(y2020, 19),
            times(feb, 1),
            times(y2040 - 1, 21),
            times(y2040, 2),
        ];
        let want = [
            [&few[0][..], &few[1]].concat(),
            few[2].clone(),
            few[3].clone(),
            few[4].clone(),
        ];
        assert_eq!(runs(&few, 100), want);
        assert_eq!(runs(&[], 100), Vec::<Vec<u64>>::new());
    }

    // Property: the text of a read of the most bodies has a form field, wherever in time they are: spread over every
    // partition, with the longest prefixes that a path gives. Source of truth: `http_max_field_value_size` of ClickHouse
    // (131,072), and the partitions of docs/spec/data.md#conventions, one for each month of 20 years and two more.
    #[test]
    fn a_read_over_all_months_has_a_form_field() {
        let month = |i: u64| 1_577_836_800 + i * 2_629_800;
        for months in [1, 86, 240] {
            let locs: Vec<Loc> = (0..u64::from(TERMS))
                .map(|i| Loc {
                    kind: 30_023,
                    created_at: month(i % months),
                    pk: format!("{i:016x}"),
                    idp: format!("{i:016x}{i:048x}"),
                })
                .collect();
            let f = Filter {
                kinds: (30_000..31_000).collect(),
                ..tagged(vec!["x".to_owned()])
            };
            let mut reads = body_reads::<Body>(&f, None, "", (&locs, RUN), &Member::Prefix(32), 1);
            // by arrival: the prefixes of `by_arrival`, and the ids of the coordinates of a filter
            let ids: Vec<String> = locs.iter().map(|l| l.idp.clone()).collect();
            let of_arrival = |l: Loc| Loc {
                pk: l.pk[8..].to_owned(),
                idp: prefix(&l.idp),
                ..l
            };
            let locs: Vec<Loc> = locs.into_iter().map(of_arrival).collect();
            let order = join(locs.iter().map(|l| format!("unhex('{}')", l.idp)));
            let runs = runs_of(&locs, RUN, &Member::Ids(&ids));
            let runs = runs.into_iter();
            reads.push(bodies_of::<Body>(runs, &exact(&f, None), Some(order), 1));
            let bytes: Vec<usize> = reads.iter().map(String::len).collect();
            assert!(
                bytes.len() == 2 && bytes.iter().all(|n| *n < FIELD_BYTES - 4_096),
                "{months}: {bytes:?}"
            );
        }
    }

    // Property: a body that two statements of one batch gave is on the page once, and the page is in its order. Source
    // of truth: docs/spec/api.md#pagination (`created_at` DESC, `id` ASC).
    #[test]
    fn a_body_once() {
        let id = |created_at: u64, id: &str| Id {
            id: id.to_owned(),
            created_at,
            kind: 1,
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
