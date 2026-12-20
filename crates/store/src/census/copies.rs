//! The copy of `relay_state_log` to ClickHouse (docs/spec/census.md#registry-writes): the census alone sends it, each
//! row once, from the rows that PostgreSQL marks as not yet copied, so a user transition needs no ClickHouse user that
//! may insert. The ClickHouse table is a plain `MergeTree` and the writer sends no dedup token, so a row sent twice
//! stays twice: a row that ClickHouse holds already is not sent, and a row of an epoch that is not acknowledged yet
//! waits for it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::Network;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use tokio::sync::watch;

use super::CensusLock;
use crate::pg::rows::registry::{self as rows, HostRow, RelayRow};
use crate::pg::rows::relay_state::{self, Logged};
use crate::writer::{CensusEpoch, HostCopy, Refused, RelayCopy, StateLogRecord, StateLogRow};
use crate::{Error, Store, ch_error};

/// The rows that one call reads: a backlog (rows of an import, a long stop) goes in parts over the rounds, and each
/// part stays a small epoch.
const READ: i64 = 10_000;

/// The keys of one ClickHouse read: each is about 25 bytes of the query, under its default limit of 256 KiB.
const PART: usize = 1_000;

/// The rows of one call in an epoch that is not acknowledged yet, by value: the value covers the row itself and each
/// equal row.
pub(super) struct Flight {
    values: HashSet<StateLogRecord>,
    /// `true` once the writer marked the rows; closed with `false` when the epoch dropped unsent or half sent.
    marked: watch::Receiver<bool>,
}

impl Flight {
    /// Its epoch can still be acknowledged.
    fn open(&self) -> bool {
        !*self.marked.borrow() && self.marked.has_changed().is_ok()
    }
}

/// A row read for the copy.
struct Read {
    row: Logged,
    value: StateLogRecord,
}

impl CensusLock {
    /// Puts into `epoch` the `relay_state_log` rows of PostgreSQL that are not `copied` and that ClickHouse does not
    /// hold, after the `hosts` and `relays` copies they cite, and the `(relay, at)` set that it read: the writer marks
    /// it `copied` after the epoch's ClickHouse steps, never `WHERE NOT copied`, so a row committed after the read
    /// waits for the next call. Once a round, before the `rounds` row of the epoch. Reads PostgreSQL on the session of
    /// the lock, and ClickHouse as the user of `store`.
    ///
    /// The drop compares whole rows, `at` cut to ms as in ClickHouse, by count: of the rows of one value it drops as
    /// many as ClickHouse holds more than PostgreSQL marks `copied`, so two equal rows of one relay in one ms each go
    /// once, and a row that a stopped epoch sent but did not mark goes no second time. A row of an earlier call whose
    /// epoch is not acknowledged yet, and each row of its value, waits for that epoch: the call sends and marks none of
    /// them, and a later call takes them once that epoch is marked or dropped. The rows of a relay that has no host (an
    /// import pseudo relay) have no copy in a census epoch: they stay unmarked, with a warning. Returns the rows put
    /// into `epoch`.
    pub async fn copy_missing(&self, store: &Store, epoch: &mut CensusEpoch) -> Result<u64, Error> {
        let busy = self.in_flight();
        let pg = self.pg.lock().await;
        let read: Vec<Read> = relay_state::not_copied(&*pg, READ)
            .await?
            .into_iter()
            .map(|row| Read {
                value: StateLogRecord::from(state_log_row(&row)),
                row,
            })
            .filter(|r| !busy.contains(&r.value))
            .collect();
        if read.is_empty() {
            return Ok(0);
        }
        let mut ms: Vec<(i32, i64)> = read.iter().map(|r| (r.row.relay, r.row.at_ms)).collect();
        ms.sort_unstable();
        ms.dedup();
        let marked = values(
            relay_state::copied_in(&*pg, &ms)
                .await?
                .iter()
                .map(|row| StateLogRecord::from(state_log_row(row))),
        );
        let held = values(in_clickhouse(store, &ms).await?);

        let mut ids: Vec<i32> = read.iter().map(|r| r.row.relay).collect();
        ids.dedup();
        let relays: HashMap<i32, RelayRow> = rows::relay_rows(&*pg, &ids)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let mut host_ids: Vec<i32> = relays.values().filter_map(|r| r.host).collect();
        host_ids.sort_unstable();
        host_ids.dedup();
        let hosts: HashMap<i32, HostRow> = rows::host_rows(&*pg, &host_ids)
            .await?
            .into_iter()
            .map(|h| (h.id, h))
            .collect();
        drop(pg);

        // ClickHouse rows of each value that no marked row accounts for: rows that this many read rows sent already.
        let mut extra: HashMap<&StateLogRecord, u64> = held
            .iter()
            .map(|(v, n)| (v, n.saturating_sub(marked.get(v).copied().unwrap_or(0))))
            .collect();
        let mut keys = Vec::with_capacity(read.len());
        let mut flight = HashSet::new();
        let mut sent = 0;
        for r in &read {
            let held = match extra.get_mut(&r.value) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            };
            if !held {
                let pushed = copies(r.row.relay, &relays, &hosts)
                    .ok_or(Refused::ZeroId)
                    .and_then(|(relay, host)| {
                        epoch.push_host_copy(host)?;
                        epoch.push_relay_copy(relay)?;
                        epoch.push_state_log(state_log_row(&r.row))
                    });
                if let Err(e) = pushed {
                    tracing::warn!(relay = r.row.relay, error = %e, "a relay_state_log row has no census copy; it stays unmarked");
                    continue;
                }
                sent += 1;
            }
            keys.push((r.row.relay, r.row.at));
            flight.insert(r.value.clone());
        }
        if keys.is_empty() {
            return Ok(0);
        }
        let (tell, marked) = watch::channel(false);
        self.flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Flight {
                values: flight,
                marked,
            });
        epoch.push_marks(keys, Arc::new(tell));
        Ok(sent)
    }

    /// The values of the rows in epochs not acknowledged yet; the flights that ended are dropped.
    fn in_flight(&self) -> HashSet<StateLogRecord> {
        let mut flights = self
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        flights.retain(Flight::open);
        flights
            .iter()
            .flat_map(|f| f.values.iter().cloned())
            .collect()
    }
}

/// The count of each value.
fn values(rows: impl IntoIterator<Item = StateLogRecord>) -> HashMap<StateLogRecord, u64> {
    let mut count = HashMap::new();
    for v in rows {
        *count.entry(v).or_insert(0) += 1;
    }
    count
}

/// The ClickHouse copies of the log rows of each `(relay, ms)` of `ms`, in their stored form.
async fn in_clickhouse(store: &Store, ms: &[(i32, i64)]) -> Result<Vec<StateLogRecord>, Error> {
    let mut held = Vec::new();
    for part in ms.chunks(PART) {
        let keys: Vec<(u32, i64)> = part
            .iter()
            .map(|&(relay, at)| (u32::try_from(relay).unwrap_or(0), at))
            .collect();
        // Qualified columns: the aliases of the select list carry the names of the columns that the filter reads.
        held.extend(
            store
                .clickhouse()
                .query(
                    "SELECT l.relay AS relay, toUnixTimestamp64Milli(l.at) AS at, \
                       CAST(l.from_state, 'Int8') AS from_state, CAST(l.to_state, 'Int8') AS to_state, \
                       CAST(l.health, 'Int8') AS health, CAST(l.round_outcome, 'Int8') AS round_outcome, \
                       l.alias_of AS alias_of, l.reason AS reason, l.round AS round \
                     FROM relay_state_log AS l WHERE (l.relay, toUnixTimestamp64Milli(l.at)) IN ?",
                )
                .bind(keys)
                .fetch_all::<StateLogRecord>()
                .await
                .map_err(ch_error("read the relay_state_log copies"))?,
        );
    }
    Ok(held)
}

/// The ClickHouse row of a PostgreSQL log row: no value is `''`, 0 for an id or a round.
fn state_log_row(row: &Logged) -> StateLogRow {
    StateLogRow {
        relay: RelayId(u32::try_from(row.relay).unwrap_or(0)),
        at_ms: row.at_ms,
        from_state: row.from_state,
        to_state: Some(row.to_state),
        health: row.health,
        outcome: row.round_outcome,
        alias_of: row.alias_of.map_or(0, |a| u32::try_from(a).unwrap_or(0)),
        reason: row.reason.clone(),
        round: row.round.map_or(0, |r| u32::try_from(r).unwrap_or(0)),
    }
}

/// The copies of `relay` and of its host; `None` for a relay with no host (an import pseudo relay).
fn copies(
    relay: i32,
    relays: &HashMap<i32, RelayRow>,
    hosts: &HashMap<i32, HostRow>,
) -> Option<(RelayCopy, HostCopy)> {
    let r = relays.get(&relay)?;
    let h = hosts.get(&r.host?)?;
    let host = HostCopy {
        id: u32::try_from(h.id).ok()?,
        name: h.name.clone(),
        network: network(&h.network)?,
    };
    let relay = RelayCopy {
        id: RelayId(u32::try_from(r.id).ok()?),
        url: r.url.clone(),
        network: network(&r.network)?,
        host: host.id,
        norm_version: u8::try_from(r.norm_version).ok()?,
        secret_path: r.secret_path,
        discovered_at_ms: r.discovered_at_ms,
        discovered_source: r.discovered_source.clone(),
    };
    Some((relay, host))
}

/// A network word, as its serde name in `core`.
fn network(word: &str) -> Option<Network> {
    Network::deserialize(word.into_deserializer())
        .map_err(|_: serde::de::value::Error| ())
        .ok()
}
