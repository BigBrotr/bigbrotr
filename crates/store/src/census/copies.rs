//! The copy of `relay_state_log` to ClickHouse (docs/spec/census.md#registry-writes): the census alone sends it, each
//! row once, from the rows that PostgreSQL marks as not yet copied, so a user transition needs no ClickHouse user that
//! may insert. The ClickHouse table is a plain `MergeTree` and the writer sends no dedup token, so a row sent twice
//! stays twice: a row that ClickHouse holds already is not sent, and a row of an epoch that is not acknowledged yet
//! waits for it. The rows of the alias tests go the same way from `alias_journal` (docs/spec/census.md#alias-journal).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::Network;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use tokio::sync::watch;
use tokio_postgres::GenericClient;

use super::CensusLock;
use crate::alias::{TestKey, TestRow};
use crate::pg::rows::alias_journal;
use crate::pg::rows::registry::{self as rows, HostRow, RelayRow};
use crate::pg::rows::relay_state::{self, Logged};
use crate::writer::{CensusEpoch, HostCopy, Refused, RelayCopy, StateLogRecord, StateLogRow};
use crate::{Error, Store, ch_error, count};

/// The rows of one read. Every row not copied goes in parts of this size until a part comes back short, all into the
/// one epoch, so none comes after the `rounds` row of that epoch: the cut by round counts on that for the rows of
/// rounds and for the rows of no round, "written at once" (docs/spec/statistics.md#reach-cut). No cap on the rows of
/// a call for that reason: the reads of a part are bounded by this size, and a call keeps about 200 bytes a row
/// (estimate) until its epoch is acknowledged, 4 MB for an import of 19,286 addresses.
const READ: usize = 10_000;

/// The keys of one ClickHouse read: each is about 25 bytes of the query, under its default limit of 256 KiB.
const PART: usize = 1_000;

/// The rows of one call in an epoch that is not acknowledged yet, by value: the value covers the row itself and each
/// equal row.
pub(super) struct Flight {
    values: HashSet<StateLogRecord>,
    /// `true` once the writer marked the rows; closed with `false` when the epoch dropped unsent or half sent.
    marked: watch::Receiver<bool>,
}

/// The epoch that tells `marked` can still be acknowledged.
fn is_open(marked: &watch::Receiver<bool>) -> bool {
    !*marked.borrow() && marked.has_changed().is_ok()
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
    /// waits for the next call. Once a round, before the `rounds` row of the epoch: it takes every row not copied, in
    /// parts of `READ` rows by key. Reads PostgreSQL on the session of the lock, which the census's own rows of a
    /// round need, so none of them commits during the call, and ClickHouse as the user of `store`.
    ///
    /// A call that fails leaves `epoch` as it was: the rows go into `epoch` after the last read, with their marks, so
    /// the call made again puts each row once. The call holds the session from before it reads the rows of the
    /// epochs not acknowledged until its own rows are among them: a second call at once on this lock waits, and
    /// then takes none of the rows of the first.
    ///
    /// The drop compares whole rows, `at` cut to ms as in ClickHouse, by count: of the rows of one value it drops as
    /// many as ClickHouse holds more than PostgreSQL marks `copied`, counted over the parts of the call, so two equal
    /// rows of one relay in one ms each go once, and a row that a stopped epoch sent but did not mark goes no second
    /// time. A row of an earlier call whose
    /// epoch is not acknowledged yet, and each row of its value, waits for that epoch: the call sends and marks none of
    /// them, and a later call takes them once that epoch is marked or dropped. The rows of a relay that has no host (an
    /// import pseudo relay) have no copy in a census epoch: they stay unmarked, with a warning. Returns the rows put
    /// into `epoch`.
    pub async fn copy_missing(&self, store: &Store, epoch: &mut CensusEpoch) -> Result<u64, Error> {
        let pg = self.pg.lock().await;
        let mut call = Call {
            busy: self.in_flight(),
            used: HashMap::new(),
            copies: CensusEpoch::new(),
            keys: Vec::new(),
            flight: HashSet::new(),
            sent: 0,
        };
        let mut after = (i32::MIN, SystemTime::UNIX_EPOCH);
        loop {
            let part = relay_state::not_copied(&*pg, after, READ).await?;
            let Some(last) = part.last() else { break };
            after = (last.relay, last.at);
            let full = part.len() == READ;
            call.part(&*pg, store, part).await?;
            if !full {
                break;
            }
        }
        if call.keys.is_empty() {
            return Ok(0);
        }
        let (tell, marked) = watch::channel(false);
        self.flights
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Flight {
                values: call.flight,
                marked,
            });
        drop(pg);
        call.copies.push_marks(call.keys, Arc::new(tell));
        epoch.absorb(call.copies);
        Ok(call.sent)
    }

    /// Puts into `epoch` the rows of `alias_journal`, the oldest `READ` of them: the writer sends them as one insert and
    /// then deletes them there. Once a round; what is more than that goes with the next one. With no row it puts nothing,
    /// so a round with no test writes nothing. Returns the rows put into `epoch`.
    ///
    /// Each row goes once: while the epoch of the call before is not acknowledged a call takes none. The first call of a
    /// census, and one after an epoch that was dropped, ask ClickHouse which of the rows it holds: an epoch that a stop
    /// cut had sent its rows and did not delete them. These are only deleted.
    pub async fn take_tests(&self, store: &Store, epoch: &mut CensusEpoch) -> Result<u64, Error> {
        let pg = self.pg.lock().await;
        let before = self.sent_tests().clone();
        if before.as_ref().is_some_and(is_open) {
            return Ok(0);
        }
        let most = i64::try_from(READ).unwrap_or(i64::MAX);
        let mut waiting = alias_journal::oldest(&*pg, most).await?;
        if waiting.is_empty() {
            return Ok(0);
        }
        let ids = waiting.iter().map(|(id, _)| *id).collect();
        if before.is_none_or(|deleted| !*deleted.borrow()) {
            let held = tests_in_clickhouse(store, &waiting).await?;
            waiting.retain(|(_, test)| !held.contains(&test.key()));
        }
        let rows: Vec<TestRow> = waiting.into_iter().map(|(_, test)| test).collect();
        let sent = count(rows.len());
        let (tell, deleted) = watch::channel(false);
        *self.sent_tests() = Some(deleted);
        epoch.push_tests(rows, ids, Arc::new(tell));
        Ok(sent)
    }

    fn sent_tests(&self) -> MutexGuard<'_, Option<watch::Receiver<bool>>> {
        self.tests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `relays` and `hosts` copies of each relay of `relays` that has a registry row with a host, in id order, each
    /// once, for a census epoch that takes the checks of these relays (`CensusEpoch::push_check` takes a row only
    /// after the copies of its relay and host). An id with no row and an import pseudo relay (no host) give none. Read
    /// on the session of the lock, as `copy_missing` reads them.
    pub async fn copies(&self, relays: &[RelayId]) -> Result<Vec<(RelayCopy, HostCopy)>, Error> {
        // An id above the key range names no row.
        let mut ids: Vec<i32> = relays
            .iter()
            .filter_map(|r| i32::try_from(r.0).ok())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let (relays, hosts) = registry_rows(&*self.pg.lock().await, &ids).await?;
        Ok(ids
            .into_iter()
            .filter_map(|id| copies(id, &relays, &hosts))
            .collect())
    }

    /// The values of the rows in epochs not acknowledged yet; the flights that ended are dropped.
    fn in_flight(&self) -> HashSet<StateLogRecord> {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        flights.retain(|f| is_open(&f.marked));
        flights
            .iter()
            .flat_map(|f| f.values.iter().cloned())
            .collect()
    }
}

/// What one `copy_missing` gathered over its parts.
struct Call {
    /// The values of the rows in epochs not acknowledged yet.
    busy: HashSet<StateLogRecord>,
    /// The rows of each value that the call took as held by ClickHouse: two equal rows can fall in two parts.
    used: HashMap<StateLogRecord, u64>,
    /// The copies of the parts read so far: an epoch of the call's own, so a read that fails leaves the caller's.
    copies: CensusEpoch,
    /// The keys of the rows put or held, for the marks.
    keys: Vec<(i32, SystemTime)>,
    flight: HashSet<StateLogRecord>,
    sent: u64,
}

impl Call {
    /// Takes the rows of `part` that are not busy and that ClickHouse does not hold, with their copies.
    async fn part(
        &mut self,
        pg: &impl GenericClient,
        store: &Store,
        part: Vec<Logged>,
    ) -> Result<(), Error> {
        let read: Vec<Read> = part
            .into_iter()
            .map(|row| Read {
                value: StateLogRecord::from(state_log_row(&row)),
                row,
            })
            .filter(|r| !self.busy.contains(&r.value))
            .collect();
        if read.is_empty() {
            return Ok(());
        }
        let mut ms: Vec<(i32, i64)> = read.iter().map(|r| (r.row.relay, r.row.at_ms)).collect();
        ms.sort_unstable();
        ms.dedup();
        let marked = values(
            relay_state::copied_in(pg, &ms)
                .await?
                .iter()
                .map(|row| StateLogRecord::from(state_log_row(row))),
        );
        let held = values(in_clickhouse(store, &ms).await?);

        let mut ids: Vec<i32> = read.iter().map(|r| r.row.relay).collect();
        ids.dedup();
        let (relays, hosts) = registry_rows(pg, &ids).await?;

        for r in read {
            // ClickHouse rows of the value that no marked row and no row taken before accounts for: rows that read
            // rows sent already.
            let used = self.used.get(&r.value).copied().unwrap_or(0);
            let extra = held
                .get(&r.value)
                .copied()
                .unwrap_or(0)
                .saturating_sub(marked.get(&r.value).copied().unwrap_or(0) + used);
            if extra > 0 {
                self.used.insert(r.value.clone(), used + 1);
            } else {
                let pushed = copies(r.row.relay, &relays, &hosts)
                    .ok_or(Refused::ZeroId)
                    .and_then(|(relay, host)| {
                        self.copies.push_host_copy(host)?;
                        self.copies.push_relay_copy(relay)?;
                        self.copies.push_state_log(state_log_row(&r.row))
                    });
                if let Err(e) = pushed {
                    tracing::warn!(relay_id = r.row.relay, error = %e, "a relay_state_log row has no census copy; it stays unmarked");
                    continue;
                }
                self.sent += 1;
            }
            self.keys.push((r.row.relay, r.row.at));
            self.flight.insert(r.value);
        }
        Ok(())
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

/// The tests of `waiting` that ClickHouse holds.
async fn tests_in_clickhouse(
    store: &Store,
    waiting: &[(i64, TestRow)],
) -> Result<HashSet<TestKey>, Error> {
    let mut held = HashSet::new();
    for part in waiting.chunks(PART) {
        let keys: Vec<(u32, i64)> = part.iter().map(|(_, test)| test.at_reference()).collect();
        held.extend(
            store
                .clickhouse()
                .query(
                    "SELECT t.reference AS reference, toUnixTimestamp64Milli(t.at) AS ms, t.url AS url, \
                       CAST(t.step, 'Int8') AS step, t.catch_all AS catch_all \
                     FROM alias_tests AS t WHERE (t.reference, toUnixTimestamp64Milli(t.at)) IN ?",
                )
                .bind(keys)
                .fetch_all::<TestKey>()
                .await
                .map_err(ch_error("read the alias tests that are stored"))?,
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

/// The registry rows of the relays `ids` and of their hosts, by id.
async fn registry_rows(
    pg: &impl GenericClient,
    ids: &[i32],
) -> Result<(HashMap<i32, RelayRow>, HashMap<i32, HostRow>), Error> {
    let relays: HashMap<i32, RelayRow> = rows::relay_rows(pg, ids)
        .await?
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    let mut host_ids: Vec<i32> = relays.values().filter_map(|r| r.host).collect();
    host_ids.sort_unstable();
    host_ids.dedup();
    let hosts = rows::host_rows(pg, &host_ids)
        .await?
        .into_iter()
        .map(|h| (h.id, h))
        .collect();
    Ok((relays, hosts))
}

/// The copies of `relay` and of its host; `None` for a relay with no row or no host (an import pseudo relay).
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
