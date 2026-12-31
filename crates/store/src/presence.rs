//! What the record knows of a relay, for whoever reads it next: which events it has, and which times were looked at. Both
//! answers flow row by row in the order of their table, so a long one costs memory neither here nor in ClickHouse.

use bigbrotr_core::{Access, EventId, Kind, RelayId, Window};
use clickhouse::{RowOwned, RowRead};
use futures_util::stream::{self, Stream};
use serde::Deserialize;

use crate::client::RowStream;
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

/// The copies of `relay` in `window`, of `kinds` or of every kind, by `created_at` and id. What an import says of the
/// relay is no word of ours, and is left out.
pub fn copies(
    store: &Store,
    relay: RelayId,
    window: Window,
    kinds: Option<&[Kind]>,
) -> impl Stream<Item = Result<Copy, Error>> + use<> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Row {
        created_at: u64,
        id: [u8; 32],
        kind: u16,
        seq: u16,
        noticed_ms: i64,
        is_auth: bool,
        is_only_announced: bool,
    }
    let of_kinds = kinds.map_or(String::new(), |kinds| {
        let kinds: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
        format!(" AND p.kind IN ({})", kinds.join(","))
    });
    // The settings: the busiest day of a relay among 100 million copies took 1.1 GB of ClickHouse without them, 340 MB with.
    // Among the rows of the last change a copy that was served, and one that needs no login, says more than the others.
    let sql = format!(
        "SELECT p.created_at AS created_at, p.id AS id, any(p.kind) AS kind, max(p.seq) AS seq, \
           toUnixTimestamp64Milli(argMin(p.noticed_at, (-toInt32(p.seq), p.noticed_at))) AS noticed_ms, \
           argMin(p.access, (-toInt32(p.seq), p.access)) = 'auth' AS is_auth, \
           argMin(p.method, (-toInt32(p.seq), p.method = 'neg')) = 'neg' AS is_only_announced \
         FROM presence_changes AS p \
         WHERE p.created_at >= ? AND p.created_at < ? AND p.relay = ? AND p.import_id = 0{of_kinds} \
         GROUP BY created_at, id ORDER BY created_at, id \
         SETTINGS optimize_aggregation_in_order = 1, max_threads = 2, max_block_size = 8192"
    );
    let rows = store.clickhouse().query(&sql);
    let rows = rows.bind(window.t_from).bind(window.t_to).bind(relay.0);
    let copy = |r: Row| Copy {
        created_at: r.created_at,
        id: EventId(r.id),
        kind: Kind(r.kind),
        seq: r.seq,
        noticed_ms: r.noticed_ms,
        access: if r.is_auth {
            Access::Auth
        } else {
            Access::Anon
        },
        is_only_announced: r.is_only_announced,
    };
    flow(rows.fetch::<Row>(), "read the copies of a relay", copy)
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
    }
    // The last row of a reading got furthest: no FINAL.
    let sql = "SELECT relay, method = 'live' AS is_live, max(access = 'auth') AS is_auth, \
                 toUnixTimestamp64Milli(started_at) AS started_ms, \
                 max(toUnixTimestamp64Milli(ended_at)) AS ended_ms, \
                 argMax(r.reached, r.ended_at) AS reached, any(r.t_to) AS t_to \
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
