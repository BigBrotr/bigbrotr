//! What the record knows of a relay, for whoever reads it next: which events it has, and which times were looked at. Both
//! answers flow row by row in the order of their table, so a long one costs memory neither here nor in ClickHouse.

use std::collections::HashMap;

use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, RelayId, Window};
use clickhouse::{RowOwned, RowRead};
use futures_util::stream::{self, Stream};
use serde::Deserialize;

use crate::client::{Client, RowStream};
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

/// What the last change of each event on a relay says, over the rows of `p`. The settings of a long read are those of
/// `copies`. Among the rows of the last change a copy that was served, and one that needs no login, says more than the others.
const LAST: &str = "any(p.kind) AS kind, max(p.seq) AS seq, \
   toUnixTimestamp64Milli(argMin(p.noticed_at, (-toInt32(p.seq), p.noticed_at))) AS noticed_ms, \
   argMin(p.access, (-toInt32(p.seq), p.access)) = 'auth' AS is_auth, \
   argMin(p.method, (-toInt32(p.seq), p.method = 'neg')) = 'neg' AS is_only_announced";

/// The copies of `relay` in `window`, of `kinds` or of every kind, by `created_at` and id. What an import says of the
/// relay is no word of ours, and is left out.
pub fn copies(
    store: &Store,
    relay: RelayId,
    window: Window,
    kinds: Option<&[Kind]>,
) -> impl Stream<Item = Result<Copy, Error>> + use<> {
    let of_kinds = kinds.map_or(String::new(), |kinds| {
        let kinds: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
        format!(" AND p.kind IN ({})", kinds.join(","))
    });
    // The settings: the busiest day of a relay among 100 million copies took 1.1 GB of ClickHouse without them, 340 MB with.
    let sql = format!(
        "SELECT p.created_at AS created_at, p.id AS id, p.relay AS relay, {LAST} FROM presence_changes AS p \
         WHERE p.created_at >= ? AND p.created_at < ? AND p.relay = ? AND p.import_id = 0{of_kinds} \
         GROUP BY created_at, id, relay ORDER BY created_at, id \
         SETTINGS optimize_aggregation_in_order = 1, max_threads = 2, max_block_size = 8192"
    );
    let rows = store.clickhouse().query(&sql);
    let rows = rows.bind(window.t_from).bind(window.t_to).bind(relay.0);
    flow(
        rows.fetch::<Last>(),
        "read the copies of a relay",
        Last::copy,
    )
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
            access: if self.is_auth {
                Access::Auth
            } else {
                Access::Anon
            },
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
        access: if r.is_auth {
            Access::Auth
        } else {
            Access::Anon
        },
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
