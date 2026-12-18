//! What the history of each relay holds, as collect's scheduler reads it from `sessions FINAL`: the written windows
//! of its closed history sessions, its history sessions that ended refused, the asked windows of its closed live
//! recoveries, and the bytes of its sessions of the last 24 h (docs/spec/collect.md#history-asks, #recovery-windows,
//! #sessions, #scheduler rule 3), and the newest id that a relay served, which its class probe asks for
//! (docs/spec/collect.md#class). Each read is one statement, with the ClickHouse user of the store: `collect` in the
//! role.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Method, RelayId, Window};
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// A `req` or `neg` session that is history, not a live recovery: a recovery asks up to its start, so its `t_to`
/// (`until` + 1) is above its started second (`net::actor`, `subscribe`), and a history window ends at or below the
/// clock of the plan, before the session starts (docs/spec/collect.md#history-asks: a live recovery is no history
/// session). In `Int128`: `t_to` × 1000 does not fit in 64 bits for every stored value.
const HISTORY: &str =
    "method IN ('req', 'neg') AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started)";

/// A live recovery: the `req` row whose `t_to` (`until` + 1) is above the second of its `started`
/// (docs/spec/collect.md#live, "The session of a recovery"). Among `req` rows, the exact complement of [`HISTORY`].
const RECOVERY: &str = "method = 'req' AND toInt128(t_to) * 1000 > toUnixTimestamp64Milli(started)";

/// The bytes served counts the sessions that ended in this span before the read (rule 3).
const SERVED_MS: i64 = 86_400_000;

/// A history session that ended `refused_age`, `refused_auth` or `refused_size`: a stop of the history of its relay
/// at its top `t_to` (docs/spec/collect.md#history-asks). Times in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub status: Status,
    pub method: Method,
    pub t_to: u64,
    pub started_ms: i64,
    pub ended_ms: i64,
}

/// One id of `sightings`.
#[derive(clickhouse::Row, Deserialize)]
struct Id {
    id: [u8; 32],
}

impl Store {
    /// Per relay, the written windows `[t_from, t_to)` of its closed history sessions, in order: what history does
    /// not ask again. A window is exactly what its session covers (docs/spec/collect.md#sessions), so a session that
    /// covers nothing, with `t_from = t_to`, gives none.
    pub async fn covered(&self) -> Result<BTreeMap<RelayId, Vec<Window>>, Error> {
        let rows: Vec<(u32, u64, u64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, t_from, t_to FROM sessions FINAL \
                 WHERE {HISTORY} AND status != 'open' AND t_from < t_to ORDER BY relay, t_from, t_to"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the covered windows"))?;
        let mut out: BTreeMap<RelayId, Vec<Window>> = BTreeMap::new();
        for (relay, t_from, t_to) in rows {
            out.entry(RelayId(relay))
                .or_default()
                .push(Window { t_from, t_to });
        }
        Ok(out)
    }

    /// Per relay, its history sessions that ended `refused_age`, `refused_auth` or `refused_size`, in order of
    /// `t_to` and start.
    pub async fn refused(&self) -> Result<BTreeMap<RelayId, Vec<Refused>>, Error> {
        let rows: Vec<(u32, u8, u8, u64, i64, i64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, toUInt8(status), toUInt8(method), t_to, toUnixTimestamp64Milli(started), \
                   toUnixTimestamp64Milli(ended) FROM sessions FINAL \
                 WHERE {HISTORY} AND status IN ('refused_age', 'refused_auth', 'refused_size') \
                 ORDER BY relay, t_to, started, id"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the refused sessions"))?;
        let mut out: BTreeMap<RelayId, Vec<Refused>> = BTreeMap::new();
        for (relay, status, method, t_to, started_ms, ended_ms) in rows {
            // The statement reads only these three statuses and the two methods (`req` 2, `neg` 3).
            let method = match method {
                2 => Method::Req,
                3 => Method::Neg,
                _ => continue,
            };
            let Ok(status) = Status::try_from(status) else {
                continue;
            };
            out.entry(RelayId(relay)).or_default().push(Refused {
                status,
                method,
                t_to,
                started_ms,
                ended_ms,
            });
        }
        Ok(out)
    }

    /// Per relay, the asked windows `[since, t_to)` of its closed live recoveries, in order of `t_to`, then `since`:
    /// history asks them again (docs/spec/collect.md#recovery-windows). `since` is in `filter` only
    /// (docs/spec/collect.md#live, "The session of a recovery"). A row whose `since` is missing, is no JSON integer,
    /// or is not below its `t_to`, or whose `filter` is no JSON object, gives no window and is counted in one log
    /// line: a parse error never opens a window from 0. Like the reads above, it scans all of `sessions`: about 0.4 s
    /// for 16 M rows, of them 4 M recoveries.
    pub async fn recoveries(&self) -> Result<BTreeMap<RelayId, Vec<Window>>, Error> {
        // JSONExtract alone reads `"123"`, `1.5` and `true` as numbers; collect writes `since` as a JSON integer.
        let rows: Vec<(u32, Option<u64>, u64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, if(JSONType(filter, 'since') IN ('Int64', 'UInt64'), \
                   JSONExtract(filter, 'since', 'Nullable(UInt64)'), NULL) AS since, t_to \
                 FROM sessions FINAL WHERE {RECOVERY} AND status != 'open' ORDER BY relay, t_to, since, id"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the recovery windows"))?;
        let mut out: BTreeMap<RelayId, Vec<Window>> = BTreeMap::new();
        let mut bad = 0_usize;
        for (relay, since, t_to) in rows {
            match since {
                Some(t_from) if t_from < t_to => {
                    out.entry(RelayId(relay))
                        .or_default()
                        .push(Window { t_from, t_to });
                }
                _ => bad += 1,
            }
        }
        if bad > 0 {
            tracing::warn!(
                rows = bad,
                "live recoveries with no `since` below their `t_to` in `filter`: no window"
            );
        }
        Ok(out)
    }

    /// The id of the newest sighting of `relay` that this installation made (`src = 0`) with `created_at` at or below
    /// `until`, of a kind outside the restricted set, the largest id on a tie: the "newest known id of that relay" of
    /// the class probe, step 4 (docs/spec/collect.md#class). An imported sighting is no proof that the relay served the
    /// id here, and no probe samples a restricted kind (docs/spec/collect.md#restricted, rule 1). `None`: the relay has
    /// no such sighting. The statement reads `sightings` backwards on its key order from `until` and stops at
    /// the first match: it reads the rows of other relays newer than the answer, and for a relay with none the whole
    /// table below `until`, once per probe.
    pub async fn newest_id(&self, relay: RelayId, until: u64) -> Result<Option<EventId>, Error> {
        let row: Option<Id> = self
            .clickhouse()
            .query(
                "SELECT id FROM sightings WHERE created_at <= ? AND relay = ? AND src = 0 AND kind NOT IN ? \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
            )
            .bind(until)
            .bind(relay.0)
            .bind(RESTRICTED.map(|k| k.0))
            .fetch_optional()
            .await
            .map_err(ch_error("read the newest id of a relay"))?;
        Ok(row.map(|r| EventId(r.id)))
    }

    /// Per relay with one, the `bytes` of its sessions of every method that ended in the 24 h up to `at`, both ends
    /// in: the order of history credit (docs/spec/collect.md#scheduler, rule 3). The sum stops at `u64::MAX`.
    pub async fn served(&self, at: SystemTime) -> Result<BTreeMap<RelayId, u64>, Error> {
        let to_ms = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(
                "SELECT relay, toUInt64(least(sum(toUInt128(bytes)), toUInt128(18446744073709551615))) \
                 FROM sessions FINAL \
                 WHERE status != 'open' AND toUnixTimestamp64Milli(ended) BETWEEN ? AND ? \
                 GROUP BY relay ORDER BY relay",
            )
            .bind(to_ms.saturating_sub(SERVED_MS))
            .bind(to_ms)
            .fetch_all()
            .await
            .map_err(ch_error("read the bytes served"))?;
        Ok(rows
            .into_iter()
            .map(|(relay, bytes)| (RelayId(relay), bytes))
            .collect())
    }
}
