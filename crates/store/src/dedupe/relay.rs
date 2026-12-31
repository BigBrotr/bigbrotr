//! The local set of a history session (docs/spec/collect.md#nip77): the ids that a relay gave this installation, to a
//! session with no key those that it gave with no AUTH, without those that an `ok` session recorded as removed there
//! (docs/spec/collect.md#audit, "Returns"); and the ones of a session that such a set left out (`lost_ids`). Whether an
//! id is removed is the rule of docs/spec/data.md#presence: a removal of it, a `gone` row or a horizon above its
//! `created_at` whose audit asked its kind, has no `back` after it and is newer than the first time of the id with each
//! method. An anonymous horizon takes no id that only authenticated sessions got.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bigbrotr_core::{Access, EventId, Kind, RelayId};
use serde::Deserialize;
use tokio::sync::OnceCell;

use crate::client::RowStream;
use crate::writer::{AUTHENTICATED, unseen};
use crate::{Error, Store, ch_error};

/// The most rows of one second that a list takes when the second has no room beside others (start value): 10 MB at the
/// 40 B of an id, inside a quarter of the part of the NIP-77 sessions on the smallest installation. A relay alone decides
/// how many of its events are of one second.
pub const SECOND_MAX: usize = 250_000;

/// The ids of the newest part of a range of `created_at`, down to `from`, a whole number of seconds: each once, sorted by
/// `created_at` then id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewestIds {
    pub from: u64,
    /// `None`: the second `from`, the newest one with an id, has too many rows for a list.
    pub ids: Option<Vec<(u64, EventId)>>,
}

/// The rows that a read gave, newest first.
#[derive(Default)]
struct Rows {
    count: usize,
    /// The seconds of the first and of the last row.
    seconds: Option<(u64, u64)>,
    ids: Vec<(u64, EventId)>,
}

impl Rows {
    fn count(&mut self, created_at: u64) {
        self.count += 1;
        self.seconds = Some((self.seconds.map_or(created_at, |s| s.0), created_at));
    }

    /// The newest part, from `from` up, of a read of `most` rows and one more; `Err`: its top second alone has more rows
    /// than that.
    fn newest(mut self, from: u64, most: usize) -> Result<NewestIds, u64> {
        match self.seconds {
            Some((first, last)) if self.count > most => {
                if first == last {
                    return Err(last);
                }
                // The last second of a list that the limit ended can lack ids.
                self.ids.retain(|(at, _)| *at > last);
                Ok(self.whole(last + 1))
            }
            _ => Ok(self.whole(from)),
        }
    }

    /// Every row from `from` up is here.
    fn whole(self, from: u64) -> NewestIds {
        let mut ids = self.ids;
        ids.reverse();
        // The rows of one id, one for each method or part not merged, come one after the other.
        ids.dedup();
        NewestIds {
            from,
            ids: Some(ids),
        }
    }

    /// The part from the second `at` up, of a read of `most` rows of this second and one more.
    fn second(self, at: u64, most: usize) -> NewestIds {
        if self.count > most {
            return NewestIds {
                from: at,
                ids: None,
            };
        }
        self.whole(at)
    }
}

/// The kinds of a read, in its `WHERE`.
fn of_kinds(kinds: Option<&[Kind]>) -> String {
    let list = |kinds: &[Kind]| {
        let kinds: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
        format!(" AND has([{}], kind)", kinds.join(","))
    };
    kinds.map(list).unwrap_or_default()
}

/// The ids that `relay` gave this installation (`src = 0`) and still has, as far as the record knows, of the kinds
/// `kinds`, that a session of `access` has to find (`unseen`): those of the newest part of `[from, to)` that takes at
/// most `most` rows, or of its top second alone with at most `SECOND_MAX`. ClickHouse drops the rows of the other relays, so
/// they cost no transfer and no memory here, and it stops where the list ends.
pub async fn relay_ids(
    store: &Store,
    (from, to): (u64, u64),
    (relay, access): (RelayId, Access),
    kinds: Option<&[Kind]>,
    most: usize,
) -> Result<NewestIds, Error> {
    let removals = Removals::of(store, (from, to), relay).await?;
    let first = relay_rows(
        store,
        (from, to),
        (relay, access),
        kinds,
        most.saturating_add(1),
        &removals,
    );
    match first.await?.newest(from, most) {
        Ok(part) => Ok(part),
        Err(second) => {
            let range = (second, second + 1);
            let of = (relay, access);
            let most = most.max(SECOND_MAX);
            let rows = relay_rows(store, range, of, kinds, most.saturating_add(1), &removals);
            Ok(rows.await?.second(second, most))
        }
    }
}

/// Every id of `relay_ids` in `range`, by reads of the `spans` of it, in their order, at most `page` rows at a time: a
/// relay can have given any number of ids in a span, also in one second. No span asks the engine nothing.
pub fn relay_set(
    store: &Store,
    range: (u64, u64),
    spans: Vec<(u64, u64)>,
    of: (RelayId, Access),
    page: usize,
) -> RelaySet<'_> {
    RelaySet {
        store,
        range,
        of,
        page,
        removals: OnceCell::new(),
        spans: spans.into_iter(),
        open: None,
    }
}

/// The reads of `relay_set`.
pub struct RelaySet<'a> {
    store: &'a Store,
    range: (u64, u64),
    of: (RelayId, Access),
    page: usize,
    /// One read for all spans.
    removals: OnceCell<Removals>,
    spans: std::vec::IntoIter<(u64, u64)>,
    /// The span that is read, and its pages.
    open: Option<(String, Pages)>,
}

impl RelaySet<'_> {
    /// The next ids, sorted by `created_at` then id, each once; it can be empty. `None` after the last.
    pub async fn next(&mut self) -> Result<Option<Vec<(u64, EventId)>>, Error> {
        loop {
            if let Some((span, pages)) = &mut self.open {
                let place = Place {
                    sql: span,
                    relay: self.of.0,
                    access: self.of.1,
                };
                let removals = || Removals::of(self.store, self.range, self.of.0);
                let removals = self.removals.get_or_try_init(removals).await?;
                let page = pages.next(self.store, place, removals).await?;
                if let Some(page) = page {
                    let held = page.into_iter().filter(|s| !s.is_lost);
                    return Ok(Some(held.map(|s| s.id).collect()));
                }
            }
            let Some((from, to)) = self.spans.next() else {
                return Ok(None);
            };
            let span = format!("created_at >= {from} AND created_at < {to}");
            let pages = Pages::of(Order::OldestFirst, usize::MAX, self.page);
            self.open = Some((span, pages));
        }
    }
}

/// The `limit` newest rows of `relay_ids` in `[from, to)`.
async fn relay_rows(
    store: &Store,
    (from, to): (u64, u64),
    (relay, access): (RelayId, Access),
    kinds: Option<&[Kind]>,
    limit: usize,
    removals: &Removals,
) -> Result<Rows, Error> {
    let at = "read the ids of a relay";
    // No `DISTINCT`: ClickHouse runs it in this order at 50 to 60 us per id. The order names the whole id.
    let read = |columns: &str| {
        store
            .clickhouse()
            .query(&format!(
                "SELECT {columns} FROM sightings \
                 WHERE created_at >= ? AND created_at < ? AND relay = ? AND src = 0 \
                   AND NOT has(?, toInt8(method)){} \
                 ORDER BY created_at DESC, id DESC LIMIT ?",
                of_kinds(kinds)
            ))
            .bind(from)
            .bind(to)
            .bind(relay.0)
            .bind(unseen(access))
            .bind(limit)
    };
    // Most relays lost nothing in the range: then the read takes no column of the removals.
    if removals.lost_none() {
        return listed(read("created_at, id").fetch(), at).await;
    }
    let place = Place {
        sql: &format!(
            "created_at >= {from} AND created_at < {to}{}",
            of_kinds(kinds)
        ),
        relay,
        access,
    };
    let mut ids = Vec::new();
    let each = |s: Settled| {
        ids.extend((!s.is_lost).then_some(s.id));
        true
    };
    let mut rows = by_pages(store, place, Order::NewestFirst, limit, removals, each).await?;
    rows.ids = ids;
    Ok(rows)
}

/// The rows of sightings in RAM at one time beside the marks of their ids: 3 MB, whatever the relay lost.
pub const PAGE: usize = 50_000;

/// The rows of a table that a read of one relay takes.
#[derive(Clone, Copy)]
struct Place<'a> {
    sql: &'a str,
    relay: RelayId,
    /// That of the session: the read has no sighting that it could not make (`unseen`).
    access: Access,
}

#[derive(Clone, Copy)]
enum Order {
    NewestFirst,
    OldestFirst,
}

/// An id of the relay whose sightings are all read.
struct Settled {
    id: (u64, EventId),
    kind: Kind,
    /// A removal of it is in force.
    is_lost: bool,
}

/// `limit` sightings of `place` at most, in `order`: `each` gets their ids, one after the other, and its `false` ends the
/// read.
async fn by_pages(
    store: &Store,
    place: Place<'_>,
    order: Order,
    limit: usize,
    removals: &Removals,
    mut each: impl FnMut(Settled) -> bool,
) -> Result<Rows, Error> {
    let mut pages = Pages::of(order, limit, PAGE);
    while let Some(page) = pages.next(store, place, removals).await? {
        for id in page {
            if !each(id) {
                return Ok(pages.got);
            }
        }
    }
    Ok(pages.got)
}

/// The sightings of a place in their order, a page of rows at a time. One statement at a time: a read that held the place of
/// one and waited for another could wait for itself.
struct Pages {
    order: Order,
    limit: usize,
    /// The most rows of a page: more than an id can have.
    page: usize,
    /// Where the next page begins, in its `WHERE`.
    rest: String,
    /// The rows so far.
    got: Rows,
    ended: bool,
}

impl Pages {
    fn of(order: Order, limit: usize, page: usize) -> Pages {
        Pages {
            order,
            limit,
            page,
            rest: String::new(),
            got: Rows::default(),
            ended: false,
        }
    }

    /// The ids of the next page, each with all its rows; `None` after the last.
    async fn next(
        &mut self,
        store: &Store,
        place: Place<'_>,
        removals: &Removals,
    ) -> Result<Option<Vec<Settled>>, Error> {
        if self.ended {
            return Ok(None);
        }
        let (desc, side) = match self.order {
            Order::NewestFirst => (" DESC", '<'),
            Order::OldestFirst => ("", '>'),
        };
        let left = self.limit - self.got.count;
        let take = self.page.min(left);
        let rest = &self.rest;
        let rows = store.clickhouse().query(&format!(
            "SELECT created_at, id, kind, method, first_seen FROM sightings \
             WHERE {}{rest} AND relay = {} AND src = 0 AND NOT has({:?}, toInt8(method)) \
             ORDER BY created_at{desc}, id{desc} LIMIT {take}",
            place.sql,
            place.relay.0,
            unseen(place.access)
        ));
        let rows = rows.fetch_all::<Sighting>().await;
        let mut rows = rows.map_err(ch_error("read the ids of a relay"))?;
        let is_last = rows.len() < take || take == left;
        if !is_last {
            // The rows of the last id of a page can go on below it, so the next page begins with them.
            let open = rows.last().map(|s| s.id);
            let whole = rows.partition_point(|s| Some(s.id) != open);
            rows.truncate(if whole > 0 { whole } else { rows.len() });
        }
        self.ended = is_last;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Ok(None);
        };
        self.rest = format!(
            " AND created_at {side}= {at} AND (created_at, id) {side} ({at}, unhex('{}'))",
            hex::encode(last.id),
            at = last.created_at
        );
        let (one, other) = (first.created_at, last.created_at);
        let marks = if removals.marked {
            marks(store, place, (one.min(other), one.max(other)), &rows).await?
        } else {
            HashMap::new()
        };
        let mut open = Open::default();
        let mut ids = Vec::new();
        for s in &rows {
            self.got.count(s.created_at);
            ids.extend(open.take(s, (removals, &marks)));
        }
        ids.extend(open.settle((removals, &marks)));
        Ok(Some(ids))
    }
}

/// The last `gone` and the last `back` of the ids of `rows` that have one: the relay can have lost a million others of
/// these seconds, and they stay on the way here.
async fn marks(
    store: &Store,
    place: Place<'_>,
    (from, to): (u64, u64),
    rows: &[Sighting],
) -> Result<HashMap<[u8; 32], Mark>, Error> {
    let ids: HashSet<&[u8; 32]> = rows.iter().map(|s| &s.id).collect();
    let mut of_range = store
        .clickhouse()
        .query(&format!(
            "SELECT id, maxIf(at, state = 'gone') AS gone, maxIf(ended, state = 'back') AS back FROM transitions \
             WHERE created_at >= {from} AND created_at <= {to} AND relay = {} GROUP BY created_at, id \
             SETTINGS optimize_aggregation_in_order = 1",
            place.relay.0
        ))
        .fetch::<Mark>();
    let mut marks = HashMap::new();
    let at = "read the transitions of the relay";
    while let Some(mark) = of_range.next().await.map_err(ch_error(at))? {
        if ids.contains(&mark.id) {
            marks.insert(mark.id, mark);
        }
    }
    Ok(marks)
}

/// The seconds of one statement of `lost_ids`, under the 262,144 bytes of a statement (`max_query_size`).
const SECONDS: usize = 10_000;

/// The ids that `relay` lost, by the record, with a `created_at` among `seconds` of `[from, to)`: `relay_ids` of the
/// same `access` leaves them out, so a session that finds one of them on the relay is the proof of its return.
/// `seconds` is not made for a relay that lost nothing there.
pub async fn lost_ids(
    store: &Store,
    (relay, access): (RelayId, Access),
    (from, to): (u64, u64),
    seconds: impl FnOnce() -> BTreeSet<u64>,
) -> Result<Vec<(u64, EventId)>, Error> {
    let removals = Removals::of(store, (from, to), relay).await?;
    if removals.lost_none() {
        return Ok(Vec::new());
    }
    let list = |seconds: &[u64]| {
        let seconds: Vec<String> = seconds.iter().map(u64::to_string).collect();
        format!("created_at IN ({})", seconds.join(","))
    };
    let seconds: Vec<u64> = seconds().into_iter().collect();
    let mut lost = Vec::new();
    for seconds in seconds.chunks(SECONDS) {
        let marked = store.clickhouse().query(&format!(
            "SELECT DISTINCT created_at FROM transitions WHERE {} AND relay = {}",
            list(seconds),
            relay.0
        ));
        let marked = marked.fetch_all::<u64>().await;
        let marked = marked.map_err(ch_error("read the transitions of the relay"))?;
        let marked: HashSet<u64> = marked.into_iter().collect();
        let mut of = seconds.to_vec();
        of.retain(|at| marked.contains(at) || removals.horizons.iter().any(|h| h.holds(*at)));
        if of.is_empty() {
            continue;
        }
        let place = Place {
            sql: &list(&of),
            relay,
            access,
        };
        let each = |s: Settled| {
            lost.extend(s.is_lost.then_some(s.id));
            true
        };
        by_pages(
            store,
            place,
            Order::OldestFirst,
            usize::MAX,
            &removals,
            each,
        )
        .await?;
    }
    Ok(lost)
}

/// The most ids of `FirstHeld::lost`.
const LOST: usize = 1_000;

/// Where what a relay holds of one kind starts in a range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirstHeld {
    /// The oldest `created_at` of the kind that the relay has, as far as the record knows; `None`: it has none.
    pub at: Option<u64>,
    /// The ids below it that an earlier session proved gone, the oldest first, 1,000 at most.
    pub lost: Vec<(u64, EventId)>,
}

/// Where what `relay` holds of each kind of `kinds` starts in `[from, to)`, as a session of `access` can say. An id that `is_gone` is one that the relay lost
/// since the record was written: it is in no answer. One read for all the kinds, the oldest first: it ends when each kind
/// has its first event, and starts again without the kinds that have one when half of them do.
pub async fn first_held(
    store: &Store,
    (relay, access): (RelayId, Access),
    (from, to): (u64, u64),
    kinds: &[Kind],
    is_gone: impl Fn(&(u64, EventId)) -> bool,
) -> Result<BTreeMap<Kind, FirstHeld>, Error> {
    let removals = Removals::of(store, (from, to), relay).await?;
    let mut firsts: BTreeMap<Kind, FirstHeld> =
        kinds.iter().map(|k| (*k, FirstHeld::default())).collect();
    let mut start = from;
    loop {
        let open: Vec<Kind> = (firsts.iter().filter(|(_, first)| first.at.is_none()))
            .map(|(kind, _)| *kind)
            .collect();
        if open.is_empty() {
            return Ok(firsts);
        }
        let place = Place {
            sql: &format!(
                "created_at >= {start} AND created_at < {to}{}",
                of_kinds(Some(&open))
            ),
            relay,
            access,
        };
        let mut left = open.len();
        let mut stopped = None;
        let each = |s: Settled| {
            let Some(first) = firsts.get_mut(&s.kind).filter(|first| first.at.is_none()) else {
                return true;
            };
            if s.is_lost {
                // The second at which a read starts again comes twice.
                let is_new = first.lost.last().is_none_or(|last| *last < s.id);
                first
                    .lost
                    .extend((is_new && first.lost.len() < LOST).then_some(s.id));
                return true;
            }
            if is_gone(&s.id) {
                return true;
            }
            first.at = Some(s.id.0);
            left -= 1;
            if left > open.len() / 2 {
                return true;
            }
            stopped = Some(s.id.0);
            false
        };
        by_pages(
            store,
            place,
            Order::OldestFirst,
            usize::MAX,
            &removals,
            each,
        )
        .await?;
        let Some(second) = stopped else {
            return Ok(firsts);
        };
        start = second;
    }
}

/// The ids of `events` of the kinds `kinds`, of the same part of `[from, to)` as `relay_ids` gives: the local set of every
/// relay with provenance `off`, when no sighting says who gave an id.
pub async fn stored_ids(
    store: &Store,
    (from, to): (u64, u64),
    kinds: Option<&[Kind]>,
    most: usize,
) -> Result<NewestIds, Error> {
    let read = |(from, to): (u64, u64), limit: usize| {
        let rows = store
            .clickhouse()
            .query(&format!(
                "SELECT created_at, id FROM events WHERE created_at >= ? AND created_at < ?{} \
                 ORDER BY created_at DESC, id DESC LIMIT ?",
                of_kinds(kinds)
            ))
            .bind(from)
            .bind(to)
            .bind(limit)
            .fetch();
        listed(rows, "read the ids of events")
    };
    let first = read((from, to), most.saturating_add(1)).await?;
    match first.newest(from, most) {
        Ok(part) => Ok(part),
        Err(second) => {
            let most = most.max(SECOND_MAX);
            let rows = read((second, second + 1), most.saturating_add(1)).await?;
            Ok(rows.second(second, most))
        }
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct Held {
    created_at: u64,
    id: [u8; 32],
}

/// Every row of `rows` is an id of the list.
async fn listed(mut rows: RowStream<Held>, at: &'static str) -> Result<Rows, Error> {
    let mut got = Rows::default();
    while let Some(k) = rows.next().await.map_err(ch_error(at))? {
        got.count(k.created_at);
        got.ids.push((k.created_at, EventId(k.id)));
    }
    Ok(got)
}

#[derive(clickhouse::Row, Deserialize)]
struct Sighting {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
    method: i8,
    first_seen: i64,
}

/// What the record says of the removals of a relay, and the marks of the ids of a page.
type Known<'a> = (&'a Removals, &'a HashMap<[u8; 32], Mark>);

/// The id whose rows come, one after the other.
#[derive(Default)]
struct Open {
    id: Option<((u64, EventId), Kind)>,
    /// Its first time with each method: rows of one method that are not merged yet have more than one.
    firsts: Vec<(i8, i64)>,
}

impl Open {
    /// The row `s` comes: `settle` of the id before it, when `s` is the first row of another one.
    fn take(&mut self, s: &Sighting, removals: Known<'_>) -> Option<Settled> {
        let id = (s.created_at, EventId(s.id));
        let before = if self.id.is_some_and(|(open, _)| open == id) {
            None
        } else {
            let before = self.settle(removals);
            self.id = Some((id, Kind(s.kind)));
            before
        };
        match self.firsts.iter_mut().find(|(m, _)| *m == s.method) {
            Some((_, first)) => *first = s.first_seen.min(*first),
            None => self.firsts.push((s.method, s.first_seen)),
        }
        before
    }

    /// Every row of the id came. A removal that is not newer than the first time of some method is older than what the
    /// relay gave then.
    fn settle(&mut self, (removals, marks): Known<'_>) -> Option<Settled> {
        let (id, kind) = self.id.take()?;
        let anonymous = self.firsts.iter().any(|(m, _)| !AUTHENTICATED.contains(m));
        let mark = marks.get(&id.1.0);
        let gone = removals.removal(id.0, kind, anonymous, mark);
        let newest = self.firsts.drain(..).map(|(_, first)| first).max();
        Some(Settled {
            id,
            kind,
            is_lost: gone.is_some_and(|at| newest.is_some_and(|seen| at > seen)),
        })
    }
}

/// What the record holds of the removals of one relay in a range.
struct Removals {
    /// The horizons that meet the range, each cut to it, so all those that cover the whole range are one.
    horizons: Vec<Horizon>,
    /// Some id has a `gone` row there.
    marked: bool,
}

#[derive(clickhouse::Row, Deserialize)]
struct Horizon {
    lo: u64,
    hi: u64,
    /// The access of its audit is `auth`.
    auth: bool,
    /// The kinds that its audit did not ask, as runs.
    skipped: Vec<(u16, u16)>,
    last: i64,
}

impl Horizon {
    fn holds(&self, created_at: u64) -> bool {
        self.lo <= created_at && created_at < self.hi
    }
}

/// The start of the last `gone` and the end of the last `back` of an id that has one, in milliseconds; 0 for none
/// (docs/spec/data.md#two-times).
#[derive(clickhouse::Row, Deserialize)]
struct Mark {
    id: [u8; 32],
    gone: i64,
    back: i64,
}

impl Removals {
    /// The removals of `relay` in `[from, to)` that the record holds now.
    async fn of(store: &Store, (from, to): (u64, u64), relay: RelayId) -> Result<Removals, Error> {
        let ch = store.clickhouse();
        let horizons = ch
            .query(
                "SELECT greatest(t_from, ?) AS lo, least(t_min, ?) AS hi, access = 'auth' AS auth, skipped, \
                   max(at) AS last FROM retention \
                 WHERE relay = ? AND t_from < ? AND t_min > ? GROUP BY lo, hi, auth, skipped",
            )
            .bind(from)
            .bind(to)
            .bind(relay.0)
            .bind(to)
            .bind(from)
            .fetch_all::<Horizon>();
        let marked = ch
            .query(
                "SELECT 1::UInt8 FROM transitions WHERE created_at >= ? AND created_at < ? AND relay = ? LIMIT 1",
            )
            .bind(from)
            .bind(to)
            .bind(relay.0)
            .fetch_optional::<u8>();
        let (horizons, marked) = tokio::join!(horizons, marked);
        Ok(Removals {
            horizons: horizons.map_err(ch_error("read the horizons of the relay"))?,
            marked: (marked.map_err(ch_error("read the transitions of the relay"))?).is_some(),
        })
    }

    /// The record holds no removal of the relay in the range.
    fn lost_none(&self) -> bool {
        self.horizons.is_empty() && !self.marked
    }

    /// The time of the last removal of an id of `kind` and of the second `created_at`, whose last changes `mark` has,
    /// with no `back` after it; `anonymous`: some anonymous session got the id. None for a kind of the restricted set:
    /// no session proves its absence, so no horizon counts for it (docs/spec/collect.md#restricted, rule 3).
    fn removal(
        &self,
        created_at: u64,
        kind: Kind,
        anonymous: bool,
        mark: Option<&Mark>,
    ) -> Option<i64> {
        if kind.is_restricted() {
            return None;
        }
        let (gone, back) = mark.map_or((0, 0), |m| (m.gone, m.back));
        let asked = |h: &&Horizon| {
            let mut skipped = h.skipped.iter();
            !skipped.any(|&(first, last)| (first..=last).contains(&kind.0))
        };
        let above = self.horizons.iter().filter(|h| h.holds(created_at));
        let proving = above.filter(|h| h.auth || anonymous).filter(asked);
        let at = gone.max(proving.map(|h| h.last).max().unwrap_or(0));
        (at > 0 && at >= back).then_some(at)
    }
}
