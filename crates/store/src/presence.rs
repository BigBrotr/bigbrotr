//! What the record knows of a relay, for whoever reads it next: which events it has, and which times were looked at. Both
//! answers flow row by row along the order of their table, so a long one costs memory neither here nor in ClickHouse.

use std::collections::HashMap;

use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, RelayId, Window};
use clickhouse::{RowOwned, RowRead};
use futures_util::stream::{self, Stream};
use serde::Deserialize;

use crate::client::{Client, Query, RowStream};
use crate::dedupe::fallback;
use crate::writer::{Looked, LookedAt};
use crate::{Error, Store, ch_error};

/// An event on a relay, as its last change left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Copy {
    pub created_at: u64,
    pub id: EventId,
    pub kind: Kind,
    /// Of the last change: an odd one says that it vanished.
    pub seq: u16,
    /// When that change was noticed first, Unix milliseconds.
    pub noticed_ms: i64,
    /// `Auth`: the relay gave it only after auth (NIP-42).
    pub access: Access,
    /// The relay announced it by NIP-77 and never served it.
    pub is_only_announced: bool,
}

impl Copy {
    pub fn is_there(&self) -> bool {
        self.seq.is_multiple_of(2)
    }

    /// `other`: another row of this copy, of its last change or of an earlier one. Of the last change one that was served, and
    /// one that took no auth, says more than the others.
    fn adds(&mut self, other: &Copy) {
        if other.seq == self.seq {
            self.noticed_ms = self.noticed_ms.min(other.noticed_ms);
            self.is_only_announced &= other.is_only_announced;
            if other.access == Access::Anon {
                self.access = Access::Anon;
            }
        }
    }

    /// The `seq` of the change that the record needs when the relay gives the event by `method` with `access` now; `None`:
    /// it says so already.
    pub fn came(&self, method: Method, access: Access) -> Option<u16> {
        if !self.is_there() {
            return self.seq.checked_add(1);
        }
        let is_served = self.is_only_announced && method != Method::Neg;
        let is_open = self.access == Access::Auth && access == Access::Anon;
        (is_served || is_open).then_some(self.seq)
    }
}

/// What the last change of each event on a relay says, over the rows of `p`: as `Copy::adds`.
const LAST: &str = "any(p.kind) AS kind, max(p.change_number) AS change_number, \
   toUnixTimestamp64Milli(argMin(p.noticed_at, (-toInt32(p.change_number), p.noticed_at))) AS noticed_ms, \
   argMin(p.with_auth, (-toInt32(p.change_number), p.with_auth)) AS with_auth, \
   argMin(p.method, (-toInt32(p.change_number), p.method = 'neg')) = 'neg' AS id_only";

/// A place in the order of the copies. Under it come the older ones, and those of its second with a smaller id.
pub type Place = (u64, EventId);

/// The copies of `relay` under `below`, down to the second `from`, of `kinds`: the newest first. What an import says of the
/// relay is no word of ours, and is left out.
pub fn copies(
    store: &Store,
    relay: RelayId,
    from: u64,
    below: Place,
    kinds: &KindRuns,
) -> impl Stream<Item = Result<Copy, Error>> + use<> {
    let rows = changes(store, relay, from, below, kinds, None).fetch::<Change>();
    let state = (Some(rows), None::<Copy>);
    stream::try_unfold(state, |(mut rows, mut last)| async move {
        while let Some(from) = &mut rows {
            let Some(row) = from.next().await.map_err(ch_error(READ_COPIES))? else {
                rows = None;
                break;
            };
            let row = row.copy();
            match &mut last {
                Some(last) if last.id == row.id => last.adds(&row),
                _ => {
                    if let Some(copy) = last.replace(row) {
                        return Ok(Some((copy, (rows, last))));
                    }
                }
            }
        }
        Ok(last.map(|copy| (copy, (rows, None))))
    })
}

/// The first of `copies`, from at most `rows` rows, and whether there can be more under the last one.
pub async fn newest(
    store: &Store,
    relay: RelayId,
    (from, below): (u64, Place),
    kinds: &KindRuns,
    rows: usize,
) -> Result<(Vec<Copy>, bool), Error> {
    let all = changes(store, relay, from, below, kinds, Some(rows));
    let all: Vec<Change> = all.fetch_all().await.map_err(ch_error(READ_COPIES))?;
    let is_cut = all.len() >= rows;
    let mut copies: Vec<Copy> = Vec::with_capacity(all.len());
    for row in all.into_iter().map(Change::copy) {
        match copies.last_mut() {
            Some(last) if last.id == row.id => last.adds(&row),
            _ => copies.push(row),
        }
    }
    // The rest of its rows can be under the cut.
    if is_cut && copies.len() > 1 {
        copies.pop();
    }
    Ok((copies, is_cut))
}

/// Those of `places` that the record has of `relay`, a few thousand at most.
pub async fn these(store: &Store, relay: RelayId, places: &[Place]) -> Result<Vec<Copy>, Error> {
    let keys = places.iter().map(|(at, id)| (*at, *id, relay));
    let keys: Vec<(u64, EventId, RelayId)> = keys.collect();
    let copies = last(store.clickhouse(), &keys).await?;
    Ok(copies.into_values().collect())
}

const READ_COPIES: &str = "read the copies of a relay";

/// The rows of `copies`, against the order of the table and so with no sort: those of one event stand together, its last
/// change first. One thread and small blocks: 10,000 rows of a relay among 100 million took 0.1 to 2 s and 135 MB.
fn changes(
    store: &Store,
    relay: RelayId,
    from: u64,
    (second, id): Place,
    kinds: &KindRuns,
    most: Option<usize>,
) -> Query {
    let of_kinds = match kinds == &KindRuns::all() {
        true => String::new(),
        false => {
            let runs = kinds.runs().iter();
            let runs: Vec<String> = runs
                .map(|[first, last]| format!("p.kind BETWEEN {first} AND {last}"))
                .collect();
            format!(" AND ({})", runs.join(" OR "))
        }
    };
    let limit = most.map_or(String::new(), |most| format!("LIMIT {most} "));
    let sql = format!(
        "SELECT p.created_at, p.id, p.kind, p.change_number, toUnixTimestamp64Milli(p.noticed_at) AS noticed_ms, \
           p.with_auth, p.method = 'neg' AS id_only \
         FROM copy_changes AS p \
         WHERE p.created_at >= ? AND (p.created_at, p.id) < (?, unhex(?)) AND p.relay_url_id = ? AND p.import_id = 0{of_kinds} \
         ORDER BY p.created_at DESC, p.id DESC, p.relay_url_id DESC, p.change_number DESC {limit}\
         SETTINGS max_threads = 1, max_block_size = 8192"
    );
    let rows = store.clickhouse().query(&sql);
    rows.bind(from)
        .bind(second)
        .bind(hex::encode(id.0))
        .bind(relay.0)
}

#[derive(clickhouse::Row, Deserialize)]
struct Change {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
    change_number: u16,
    noticed_ms: i64,
    with_auth: bool,
    id_only: bool,
}

impl Change {
    fn copy(self) -> Copy {
        Copy {
            created_at: self.created_at,
            id: EventId(self.id),
            kind: Kind(self.kind),
            seq: self.change_number,
            noticed_ms: self.noticed_ms,
            access: Access::of_auth(self.with_auth),
            is_only_announced: self.id_only,
        }
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct Last {
    created_at: u64,
    id: [u8; 32],
    relay_url_id: u32,
    kind: u16,
    change_number: u16,
    noticed_ms: i64,
    with_auth: bool,
    id_only: bool,
}

impl Last {
    fn copy(self) -> Copy {
        Copy {
            created_at: self.created_at,
            id: EventId(self.id),
            kind: Kind(self.kind),
            seq: self.change_number,
            noticed_ms: self.noticed_ms,
            access: Access::of_auth(self.with_auth),
            is_only_announced: self.id_only,
        }
    }
}

/// Those of `events`, each with its second, that the record has of the relay beside it. A key costs a granule or two of its
/// month, like the known read.
pub(crate) async fn last(
    ch: &Client,
    events: &[(u64, EventId, RelayId)],
) -> Result<HashMap<(EventId, RelayId), Copy>, Error> {
    let mut found = HashMap::new();
    for batch in events.chunks(fallback::BATCH) {
        let mut data = Vec::with_capacity(batch.len() * 44);
        for (created_at, id, relay) in batch {
            data.extend_from_slice(&created_at.to_le_bytes());
            data.extend_from_slice(&id.0);
            data.extend_from_slice(&relay.0.to_le_bytes());
        }
        let (bytes, fields) = fallback::bytes_of(&data, 0);
        let keys = "FROM (SELECT arrayJoin(range(intDiv(length(bytes), 44))) AS n)";
        let id = "toFixedString(substring(bytes, n * 44 + 9, 32), 32)";
        let sql = format!(
            "SELECT p.created_at AS created_at, p.id AS id, p.relay_url_id AS relay_url_id, {LAST} \
             FROM copy_changes AS p PREWHERE p.id IN ({bytes} SELECT {id} {keys}) \
             WHERE (p.created_at, p.id, p.relay_url_id) IN ({bytes} \
               SELECT reinterpretAsUInt64(substring(bytes, n * 44 + 1, 8)), {id}, \
                      reinterpretAsUInt32(substring(bytes, n * 44 + 41, 4)) {keys}) AND p.import_id = 0 \
             GROUP BY created_at, id, relay_url_id SETTINGS local_filesystem_read_method = 'pread'"
        );
        let rows = fallback::with_fields(ch.query(&sql), &fields);
        let rows: Vec<Last> = rows
            .fetch_all()
            .await
            .map_err(ch_error("read what relays had before"))?;
        found.extend(
            rows.into_iter()
                .map(|r| ((EventId(r.id), RelayId(r.relay_url_id)), r.copy())),
        );
    }
    Ok(found)
}

/// Every time that was looked at, relay by relay, those of one relay in the order in which the readings began. One that got
/// nowhere is not there. What the record lost since is still in it (`Looked::left`).
pub fn looked(store: &Store) -> impl Stream<Item = Result<Looked, Error>> + use<> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Row {
        relay_url_id: u32,
        is_live: bool,
        with_auth: bool,
        started_ms: i64,
        ended_ms: i64,
        read_back_to: u64,
        created_to: u64,
        not_given: u32,
        kinds: KindRuns,
    }
    // The last row of a reading got furthest: no FINAL.
    let sql = "SELECT relay_url_id, looks_at = 'live' AS is_live, max(r.with_auth) AS with_auth, \
                 toUnixTimestamp64Milli(started_at) AS started_ms, \
                 max(toUnixTimestamp64Milli(ended_at)) AS ended_ms, \
                 argMax(r.read_back_to, r.ended_at) AS read_back_to, any(r.created_to) AS created_to, \
                 argMax(r.ids_not_given, r.ended_at) AS not_given, argMax(r.kinds, r.ended_at) AS kinds \
               FROM readings AS r GROUP BY relay_url_id, started_at, looks_at \
               HAVING if(is_live, started_ms < ended_ms, read_back_to < created_to) ORDER BY relay_url_id, started_at, looks_at \
               SETTINGS optimize_aggregation_in_order = 1, max_threads = 2";
    let rows = store.clickhouse().query(sql).fetch::<Row>();
    let looked = |r: Row| Looked {
        relay: RelayId(r.relay_url_id),
        access: Access::of_auth(r.with_auth),
        kinds: r.kinds,
        at: if r.is_live {
            LookedAt::Heard {
                from_ms: r.started_ms,
                until_ms: r.ended_ms,
            }
        } else {
            LookedAt::Read {
                window: Window {
                    t_from: r.read_back_to,
                    t_to: r.created_to,
                },
                started_ms: r.started_ms,
                ended_ms: r.ended_ms,
                not_given: r.not_given,
            }
        },
    };
    flow(rows, "read the times that were looked at", looked)
}

/// What the record had and lost: a look that was under way between the two moments says nothing of it any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    pub window: Window,
    pub kinds: KindRuns,
    pub from_ms: i64,
    pub until_ms: i64,
}

/// All that is to be read again.
pub async fn lost(store: &Store) -> Result<Vec<Lost>, Error> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        created_from: u64,
        created_to: u64,
        kinds: KindRuns,
        from_ms: i64,
        until_ms: i64,
    }
    let sql = "SELECT created_from, created_to, kinds, toUnixTimestamp64Milli(ended_from) AS from_ms, \
                      toUnixTimestamp64Milli(ended_to) AS until_ms FROM lost ORDER BY ALL";
    let rows: Vec<Row> = (store.clickhouse().query(sql).fetch_all().await)
        .map_err(ch_error("read what was lost"))?;
    let lost = |r: Row| Lost {
        window: Window {
            t_from: r.created_from,
            t_to: r.created_to,
        },
        kinds: r.kinds,
        from_ms: r.from_ms,
        until_ms: r.until_ms,
    };
    Ok(rows.into_iter().map(lost).collect())
}

impl Looked {
    /// The same look in pieces, each with the kinds of which it still says something: none, where all of them are `lost`.
    pub fn left(self, lost: &[Lost]) -> Vec<Looked> {
        let (from_ms, until_ms) = match self.at {
            LookedAt::Heard { from_ms, until_ms } => (from_ms, until_ms),
            LookedAt::Read {
                started_ms,
                ended_ms,
                ..
            } => (started_ms, ended_ms),
        };
        let was_there = |l: &&Lost| l.from_ms <= until_ms && from_ms <= l.until_ms;
        lost.iter().filter(was_there).fold(vec![self], |left, l| {
            left.into_iter().flat_map(|look| look.cut(l)).collect()
        })
    }

    fn cut(self, lost: &Lost) -> Vec<Looked> {
        let time = self.at.time();
        let inside = time.and(lost.window);
        if inside.is_empty() {
            return vec![self];
        }
        let around = time.without(lost.window).map(|w| (w, self.kinds.clone()));
        let inside = [(inside, self.kinds.without(&lost.kinds))];
        let piece = |(window, kinds)| Looked {
            kinds,
            at: self.at.only(window),
            ..self.clone()
        };
        around.chain(inside).map(piece).collect()
    }
}

impl LookedAt {
    /// The `created_at` of it, or the time of arrival, which is the same for an event that comes live.
    fn time(self) -> Window {
        let second = |ms: i64| u64::try_from(ms / 1_000).unwrap_or(0);
        match self {
            LookedAt::Heard { from_ms, until_ms } => Window {
                t_from: second(from_ms),
                t_to: second(until_ms),
            },
            LookedAt::Read { window, .. } => window,
        }
    }

    /// The part `window` of its time.
    fn only(self, window: Window) -> LookedAt {
        let ms = |second: u64| i64::try_from(second.saturating_mul(1_000)).unwrap_or(i64::MAX);
        match self {
            LookedAt::Heard { from_ms, until_ms } => LookedAt::Heard {
                from_ms: from_ms.max(ms(window.t_from)),
                until_ms: until_ms.min(ms(window.t_to)),
            },
            LookedAt::Read {
                started_ms,
                ended_ms,
                not_given,
                ..
            } => LookedAt::Read {
                window,
                started_ms,
                ended_ms,
                not_given,
            },
        }
    }
}

/// Each row as it comes, as `made` makes it; `at` is what an error says that was done.
fn flow<R: RowOwned + RowRead, T>(
    rows: RowStream<R>,
    at: &'static str,
    made: fn(R) -> T,
) -> impl Stream<Item = Result<T, Error>> {
    stream::try_unfold(rows, move |mut rows| async move {
        let row = rows.next().await.map_err(ch_error(at))?;
        Ok(row.map(|r| (made(r), rows)))
    })
}
