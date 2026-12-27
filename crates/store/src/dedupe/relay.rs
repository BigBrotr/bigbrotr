//! The local set of a history session (docs/spec/collect.md#nip77): the ids that a relay gave this installation, to a
//! session with no key those that it gave with no AUTH, without those that an `ok` session recorded as removed there
//! (docs/spec/collect.md#audit, "Returns"); and the ones of a session that such a set left out (`lost_ids`). Whether an
//! id is removed is the rule of docs/spec/data.md#presence: a removal of it, a `gone` row or a horizon above its
//! `created_at` whose audit asked its kind, has no `back` after it and is newer than the first time of the id with each
//! method. An anonymous horizon takes no id that only authenticated sessions got.

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::{Access, EventId, Kind, RelayId};
use serde::Deserialize;

use crate::client::RowStream;
use crate::writer::{AUTHENTICATED, unseen};
use crate::{Error, Store, ch_error};

/// The ids of the newest part of a range of `created_at`, down to `from`, a whole number of seconds: each once, sorted by
/// `created_at` then id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewestIds {
    pub from: u64,
    pub ids: Vec<(u64, EventId)>,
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
    /// than that, so this second is read whole. A part is never shorter.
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
        NewestIds { from, ids }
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
/// most `most` rows. ClickHouse drops the rows of the other relays, so they cost no transfer and no memory here, and it
/// stops where the list ends.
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
            let rows = relay_rows(store, range, of, kinds, usize::MAX, &removals);
            Ok(rows.await?.whole(second))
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
    let mut rows = read("created_at, id, kind, method, first_seen").fetch::<Sighting>();
    let (mut got, mut open) = (Rows::default(), Open::default());
    while let Some(s) = rows.next().await.map_err(ch_error(at))? {
        got.count(s.created_at);
        got.ids.extend(open.take(&s, removals, false));
    }
    got.ids.extend(open.settle(removals, false));
    Ok(got)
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
    let marked: HashSet<u64> = removals.marks.values().map(|m| m.created_at).collect();
    let seconds: Vec<u64> = (seconds().into_iter())
        .filter(|at| marked.contains(at) || removals.horizons.iter().any(|h| h.holds(*at)))
        .collect();
    let at = "read the ids that a relay lost";
    let mut lost = Vec::new();
    for seconds in seconds.chunks(SECONDS) {
        let mut rows = store
            .clickhouse()
            .query(
                "SELECT created_at, id, kind, method, first_seen FROM sightings \
                 WHERE created_at IN ? AND relay = ? AND src = 0 AND NOT has(?, toInt8(method)) \
                 ORDER BY created_at, id",
            )
            .bind(seconds)
            .bind(relay.0)
            .bind(unseen(access))
            .fetch::<Sighting>();
        let mut open = Open::default();
        while let Some(s) = rows.next().await.map_err(ch_error(at))? {
            lost.extend(open.take(&s, &removals, true));
        }
        lost.extend(open.settle(&removals, true));
    }
    Ok(lost)
}

/// The ids of `events` of the kinds `kinds`, of the newest part of `[from, to)` that takes at most `most` rows: the local
/// set of every relay with provenance `off`, when no sighting says who gave an id.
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
        Err(second) => Ok(read((second, second + 1), usize::MAX).await?.whole(second)),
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

/// The id whose rows come, one after the other.
#[derive(Default)]
struct Open {
    id: Option<((u64, EventId), Kind)>,
    /// Its first time with each method: rows of one method that are not merged yet have more than one.
    firsts: Vec<(i8, i64)>,
}

impl Open {
    /// The row `s` comes: `settle` of the id before it, when `s` is the first row of another one.
    fn take(&mut self, s: &Sighting, removals: &Removals, lost: bool) -> Option<(u64, EventId)> {
        let id = (s.created_at, EventId(s.id));
        let before = if self.id.is_some_and(|(open, _)| open == id) {
            None
        } else {
            let before = self.settle(removals, lost);
            self.id = Some((id, Kind(s.kind)));
            before
        };
        match self.firsts.iter_mut().find(|(m, _)| *m == s.method) {
            Some((_, first)) => *first = s.first_seen.min(*first),
            None => self.firsts.push((s.method, s.first_seen)),
        }
        before
    }

    /// Every row of the id came: the id, when the relay has it, or, with `lost`, when it lost it. A removal that is not
    /// newer than the first time of some method is older than what the relay gave then.
    fn settle(&mut self, removals: &Removals, lost: bool) -> Option<(u64, EventId)> {
        let (id, kind) = self.id.take()?;
        let anonymous = self.firsts.iter().any(|(m, _)| !AUTHENTICATED.contains(m));
        let gone = removals.removal(id, kind, anonymous);
        let newest = self.firsts.drain(..).map(|(_, first)| first).max();
        let removed = gone.is_some_and(|at| newest.is_some_and(|seen| at > seen));
        (removed == lost).then_some(id)
    }
}

/// What the record holds of the removals of one relay in a range.
struct Removals {
    /// The horizons that meet the range, each cut to it, so all those that cover the whole range are one.
    horizons: Vec<Horizon>,
    marks: HashMap<[u8; 32], Mark>,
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

/// The last `gone` and the last `back` of an id that has one, in milliseconds; 0 for none.
#[derive(clickhouse::Row, Deserialize)]
struct Mark {
    created_at: u64,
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
        let marks = ch
            .query(
                "SELECT created_at, id, maxIf(at, state = 'gone') AS gone, maxIf(at, state = 'back') AS back \
                 FROM transitions WHERE created_at >= ? AND created_at < ? AND relay = ? GROUP BY created_at, id",
            )
            .bind(from)
            .bind(to)
            .bind(relay.0)
            .fetch_all::<Mark>();
        let (horizons, marks) = tokio::join!(horizons, marks);
        let marks = marks.map_err(ch_error("read the transitions of the relay"))?;
        Ok(Removals {
            horizons: horizons.map_err(ch_error("read the horizons of the relay"))?,
            marks: marks.into_iter().map(|m| (m.id, m)).collect(),
        })
    }

    /// The record holds no removal of the relay in the range.
    fn lost_none(&self) -> bool {
        self.horizons.is_empty() && self.marks.is_empty()
    }

    /// The time of the last removal of an id of `kind` with no `back` after it; `anonymous`: some anonymous session got the
    /// id. None for a kind of the restricted set: no session proves its absence, so no horizon counts for it
    /// (docs/spec/collect.md#restricted, rule 3).
    fn removal(
        &self,
        (created_at, id): (u64, EventId),
        kind: Kind,
        anonymous: bool,
    ) -> Option<i64> {
        if kind.is_restricted() {
            return None;
        }
        let mark = self.marks.get(&id.0);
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
