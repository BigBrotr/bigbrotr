//! What the record knows of a relay, for whoever reads it next: which events it has, and which times were looked at. Both
//! answers flow row by row along the order of their table, so a long one costs memory neither here nor in ClickHouse.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::policy::RESTRICTED;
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
    /// `Auth`: the relay gave it only after a login.
    pub access: Access,
    /// The relay announced it by NIP-77 and never served it.
    pub is_only_announced: bool,
}

impl Copy {
    pub fn is_there(&self) -> bool {
        self.seq.is_multiple_of(2)
    }

    /// `other`: another row of this copy, of its last change or of an earlier one. Of the last change one that was served, and
    /// one that needs no login, says more than the others.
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
const LAST: &str = "any(p.kind) AS kind, max(p.seq) AS seq, \
   toUnixTimestamp64Milli(argMin(p.noticed_at, (-toInt32(p.seq), p.noticed_at))) AS noticed_ms, \
   argMin(p.access, (-toInt32(p.seq), p.access)) = 'auth' AS is_auth, \
   argMin(p.method, (-toInt32(p.seq), p.method = 'neg')) = 'neg' AS is_only_announced";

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

/// The `most` events of `window` that most relays gave this installation without a login. None is of a kind that must not be
/// asked, or of one with versions: a relay can lack an old one and hide nothing.
pub async fn most_held(store: &Store, window: Window, most: usize) -> Result<Vec<EventId>, Error> {
    let sql = format!(
        "SELECT id FROM presence_changes WHERE created_at >= ? AND created_at < ? AND import_id = 0 AND seq = 0 \
           AND access = 'anon' AND method != 'neg' AND kind NOT IN ? \
           AND NOT (kind IN (0, 3) OR kind >= 10000 AND kind < 20000 OR kind >= 30000 AND kind < 40000) \
         GROUP BY created_at, id ORDER BY uniqExact(relay) DESC, id LIMIT {most} \
         SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000"
    );
    let rows = store.clickhouse().query(&sql);
    let rows: Vec<Id> = (rows.bind(window.t_from).bind(window.t_to))
        .bind(RESTRICTED.map(|k| k.0))
        .fetch_all()
        .await
        .map_err(ch_error("read the events that most relays have"))?;
    Ok(rows.into_iter().map(|r| EventId(r.id)).collect())
}

/// An event that `relay` gives to everyone, as this installation saw it: one of the newest of the last `GIVEN_S` before `now`.
pub async fn given_id(
    store: &Store,
    relay: RelayId,
    now: SystemTime,
) -> Result<Option<EventId>, Error> {
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let time = (now.saturating_sub(GIVEN_S), (now, EventId([0; 32])));
    let (copies, _) = newest(store, relay, time, &KindRuns::asked(None), GIVEN).await?;
    let is_given = |c: &&Copy| {
        c.is_there()
            && !c.is_only_announced
            && c.access == Access::Anon
            && !c.kind.is_restricted()
            && !c.kind.has_versions()
    };
    Ok(copies.iter().find(is_given).map(|c| c.id))
}

/// The copies of a relay in which `given_id` looks for one that everyone gets.
const GIVEN: usize = 200;
/// And how old one is at most, 30 days: for a relay with none the read would go through the whole record.
const GIVEN_S: u64 = 30 * 86_400;

#[derive(clickhouse::Row, Deserialize)]
struct Id {
    id: [u8; 32],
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
        "SELECT p.created_at, p.id, p.kind, p.seq, toUnixTimestamp64Milli(p.noticed_at) AS noticed_ms, \
           p.access = 'auth' AS is_auth, p.method = 'neg' AS is_only_announced \
         FROM presence_changes AS p \
         WHERE p.created_at >= ? AND (p.created_at, p.id) < (?, unhex(?)) AND p.relay = ? AND p.import_id = 0{of_kinds} \
         ORDER BY p.created_at DESC, p.id DESC, p.relay DESC, p.seq DESC {limit}\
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
    seq: u16,
    noticed_ms: i64,
    is_auth: bool,
    is_only_announced: bool,
}

impl Change {
    fn copy(self) -> Copy {
        Copy {
            created_at: self.created_at,
            id: EventId(self.id),
            kind: Kind(self.kind),
            seq: self.seq,
            noticed_ms: self.noticed_ms,
            access: access(self.is_auth),
            is_only_announced: self.is_only_announced,
        }
    }
}

fn access(is_auth: bool) -> Access {
    match is_auth {
        true => Access::Auth,
        false => Access::Anon,
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct Last {
    created_at: u64,
    id: [u8; 32],
    relay: u32,
    kind: u16,
    seq: u16,
    noticed_ms: i64,
    is_auth: bool,
    is_only_announced: bool,
}

impl Last {
    fn copy(self) -> Copy {
        Copy {
            created_at: self.created_at,
            id: EventId(self.id),
            kind: Kind(self.kind),
            seq: self.seq,
            noticed_ms: self.noticed_ms,
            access: access(self.is_auth),
            is_only_announced: self.is_only_announced,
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
            "SELECT p.created_at AS created_at, p.id AS id, p.relay AS relay, {LAST} \
             FROM presence_changes AS p PREWHERE p.id IN ({bytes} SELECT {id} {keys}) \
             WHERE (p.created_at, p.id, p.relay) IN ({bytes} \
               SELECT reinterpretAsUInt64(substring(bytes, n * 44 + 1, 8)), {id}, \
                      reinterpretAsUInt32(substring(bytes, n * 44 + 41, 4)) {keys}) AND p.import_id = 0 \
             GROUP BY created_at, id, relay SETTINGS local_filesystem_read_method = 'pread'"
        );
        let rows = fallback::with_fields(ch.query(&sql), &fields);
        let rows: Vec<Last> = rows
            .fetch_all()
            .await
            .map_err(ch_error("read what relays had before"))?;
        found.extend(
            rows.into_iter()
                .map(|r| ((EventId(r.id), RelayId(r.relay)), r.copy())),
        );
    }
    Ok(found)
}

/// Every time that was looked at, relay by relay, those of one relay in the order in which the readings began. One that got
/// nowhere is not there.
pub fn looked(store: &Store) -> impl Stream<Item = Result<Looked, Error>> + use<> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Row {
        relay: u32,
        is_live: bool,
        is_auth: bool,
        started_ms: i64,
        ended_ms: i64,
        reached: u64,
        t_to: u64,
        kinds: KindRuns,
    }
    // The last row of a reading got furthest: no FINAL.
    let sql = "SELECT relay, method = 'live' AS is_live, max(access = 'auth') AS is_auth, \
                 toUnixTimestamp64Milli(started_at) AS started_ms, \
                 max(toUnixTimestamp64Milli(ended_at)) AS ended_ms, \
                 argMax(r.reached, r.ended_at) AS reached, any(r.t_to) AS t_to, \
                 any(r.kinds) AS kinds \
               FROM readings AS r GROUP BY relay, started_at, method \
               HAVING is_live OR reached < t_to ORDER BY relay, started_at, method \
               SETTINGS optimize_aggregation_in_order = 1, max_threads = 2";
    let rows = store.clickhouse().query(sql).fetch::<Row>();
    let looked = |r: Row| Looked {
        relay: RelayId(r.relay),
        access: access(r.is_auth),
        kinds: r.kinds,
        at: if r.is_live {
            LookedAt::Heard {
                from_ms: r.started_ms,
                until_ms: r.ended_ms,
            }
        } else {
            LookedAt::Read {
                window: Window {
                    t_from: r.reached,
                    t_to: r.t_to,
                },
                started_ms: r.started_ms,
            }
        },
    };
    flow(rows, "read the times that were looked at", looked)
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
