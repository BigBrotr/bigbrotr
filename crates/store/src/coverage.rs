//! What the history of each relay holds, as collect's scheduler reads it from `sessions FINAL`: the written windows
//! of its closed history sessions, its history sessions that ended refused, the asked windows of its closed live
//! recoveries, the bytes of its sessions of the last 24 h (docs/spec/collect.md#history-asks, #recovery-windows,
//! #sessions, #scheduler rule 3), the sums of its closed history sessions per month (docs/spec/data.md#sessions), the
//! history ends of a relay since its probe (docs/spec/collect.md#spot-checks, "3 in a row" and "Depth limit"), and the
//! last revisit of each relay (docs/spec/collect.md#recent-walk); and
//! from `sightings`, the newest id that a relay served, which its class probe asks for (docs/spec/collect.md#class),
//! the ids held elsewhere, which the spot check "absence of ids held elsewhere" and probe step 4 ask, and the kinds of
//! the ids that a relay gave and a session claims absent (docs/spec/collect.md#spot-checks). Each read here is one statement, but that of the
//! kinds, one for each 10,000 ids, with the ClickHouse user of the store: `collect` in the role. The targets of the
//! deletion requests that a relay gave, which the spot check "deletion" asks, are in `deletion`; the denominators of a
//! count, for the readers of the statistics, in `denominators`; those of a count of any time now in `window`.

mod deletion;
mod denominators;
mod window;

use std::collections::{BTreeMap, HashSet};
use std::time::SystemTime;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::session::Status;
pub(crate) use bigbrotr_core::unix_ms;
use bigbrotr_core::{EventId, Kind, Method, RelayId, Window};
use serde::Deserialize;

use crate::{Error, Store, ch_error};

pub use deletion::Target;
pub use denominators::{Count, Denominators, denominators, weighed};
pub use window::{Covered, window};

/// A `req` or `neg` session that is history, not a live recovery: a recovery asks up to its start, so its `t_to`
/// (`until` + 1) is above its started second (`net::actor`, `subscribe`), and a history window ends at or below the
/// clock of the plan, before the session starts (docs/spec/collect.md#history-asks: a live recovery is no history
/// session). In `Int128`: `t_to` × 1000 does not fit in 64 bits for every stored value.
pub const HISTORY: &str =
    "method IN ('req', 'neg') AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started)";

/// A live recovery: the `req` row whose `t_to` (`until` + 1) is above the second of its `started`
/// (docs/spec/collect.md#live, "The session of a recovery"). Among `req` rows, the exact complement of [`HISTORY`].
const RECOVERY: &str = "method = 'req' AND toInt128(t_to) * 1000 > toUnixTimestamp64Milli(started)";

/// A revisit of the recent window, by the note of its `filter` (docs/spec/collect.md#sessions). It is no part of the
/// history of its relay: it stops nothing and counts in no sum, and only what it covers history does not ask again. No
/// window and no clock tells it apart: a revisit that a relay refused in a live gap has its top inside the window of the
/// recovery that follows, and a history session lies above the cursor that it moved.
pub const REVISIT: &str = "JSONExtractBool(filter, 'revisit')";

/// The window `[asked.1, asked.2)` of `created_at` that a closed `req` or `neg` row of `sessions` stands for: the
/// written one; when that covers nothing, the asked one, `[since, until + 1)` of `filter`
/// (docs/spec/data.md#sessions). JSONExtract alone reads `"123"`, `1.5` and `true` as numbers; collect writes both as
/// JSON integers. A filter without them leaves the empty written window: a parse error never opens a window from 0.
pub const ASKED: &str = "if(t_from >= t_to AND JSONType(filter, 'since') IN ('Int64', 'UInt64') \
       AND JSONType(filter, 'until') IN ('Int64', 'UInt64') \
       AND ifNull(JSONExtract(filter, 'since', 'Nullable(UInt64)') <= JSONExtract(filter, 'until', 'Nullable(UInt64)'), 0), \
     (JSONExtractUInt(filter, 'since'), least(JSONExtractUInt(filter, 'until'), 18446744073709551614) + 1), \
     (t_from, t_to))";

/// The kinds whose ids a check of an absence asks (docs/spec/collect.md#spot-checks): `RESTRICTED`, the one value to
/// bind, is none of them, and no kind with versions is (`Kind::has_versions`).
const CHECKED: &str = "kind NOT IN ? AND kind NOT IN (0, 3) AND kind NOT BETWEEN 10000 AND 19999 \
     AND kind NOT BETWEEN 30000 AND 39999";

/// The bytes served counts the sessions that ended in this span before the read (rule 3).
const SERVED_MS: i64 = 86_400_000;

// docs/spec/collect.md#history-asks.
/// A history session that ended `refused_age`, `refused_auth` or `refused_size`: a stop of the history of its relay at
/// its top `t_to`. Times in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub status: Status,
    pub method: Method,
    pub t_to: u64,
    pub started_ms: i64,
    pub ended_ms: i64,
}

/// The closed history sessions of one relay in one month: the sums of their `found`, `bytes` and `pages`, and their
/// number (docs/spec/data.md#sessions). A sum stops at `u64::MAX`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistorySum {
    pub found: u64,
    pub bytes: u64,
    pub pages: u64,
    pub sessions: u64,
}

/// One id of `sightings`.
#[derive(clickhouse::Row, Deserialize)]
struct Id {
    id: [u8; 32],
}

/// An id that this installation holds from other relays and never from the relay asked: the pool of the spot check
/// "absence of ids held elsewhere" and of probe step 4 (docs/spec/collect.md#spot-checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    pub id: EventId,
    pub kind: Kind,
    pub created_at: u64,
    /// The relays that gave it to this installation (`src = 0`).
    pub copies: u32,
}

/// One row of the statement of `held_elsewhere`: `held_kind` is `any(kind)`, an alias that is not the column `kind`
/// of its `WHERE`.
#[derive(clickhouse::Row, Deserialize)]
struct HeldRow {
    id: [u8; 32],
    held_kind: u16,
    created_at: u64,
    copies: u32,
}

/// One row of the statement of `kinds`, with `held_kind` as in [`HeldRow`].
#[derive(clickhouse::Row, Deserialize)]
struct KindRow {
    created_at: u64,
    id: [u8; 32],
    held_kind: u16,
}

/// The seconds of one statement of `kinds`, whose text the engine takes up to 262,144 bytes (`max_query_size`); a second
/// takes at most 21 bytes.
const SECONDS: usize = 10_000;

/// A closed history session of one relay, as the rules "3 in a row" and "Depth limit" read it
/// (docs/spec/collect.md#spot-checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEnd {
    pub method: Method,
    pub status: Status,
    /// The window that [`ASKED`] gives.
    pub asked: Window,
    /// When it ended, Unix seconds.
    pub ended: u64,
    /// It is a revisit of the recent window, no session of the relay's history.
    pub revisit: bool,
}

/// A closed revisit of the recent window of a relay, as the next one goes on from it
/// (docs/spec/collect.md#recent-walk).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revisited {
    pub status: Status,
    /// `[since, until + 1)` of its `filter`, also when it covered a part of it.
    pub asked: Window,
    pub written: Window,
    /// Unix seconds, as `ended`.
    pub started: u64,
    pub ended: u64,
}

/// The final row of a NIP-77 session that stopped before the end of its window (`Store::cuts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    /// The stretch that it covers.
    pub window: Window,
    /// The ids unserved by the relay, and the size of its set in the stretch.
    pub missing: u64,
    pub remote_ids: u64,
    pub ended_ms: i64,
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

    /// The NIP-77 sessions of `relay` that stopped before the end of their window with a stretch at or above `from`, in
    /// order of `t_from` and end (docs/spec/collect.md#nip77, "Pieces"): what the next session of that window goes on
    /// from.
    pub async fn cuts(&self, relay: RelayId, from: u64) -> Result<Vec<Cut>, Error> {
        let rows: Vec<(u64, u64, u64, u64, i64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT t_from, t_to, missing, remote_ids, toUnixTimestamp64Milli(ended) AS ended_ms \
                 FROM sessions FINAL \
                 WHERE relay = ? AND {HISTORY} AND method = 'neg' AND status = 'no_credit' \
                   AND t_from < t_to AND t_from >= ? ORDER BY t_from, ended, id"
            ))
            .bind(relay.0)
            .bind(from)
            .fetch_all()
            .await
            .map_err(ch_error("read the cut sessions"))?;
        let cut = |(t_from, t_to, missing, remote_ids, ended_ms)| Cut {
            window: Window { t_from, t_to },
            missing,
            remote_ids,
            ended_ms,
        };
        Ok(rows.into_iter().map(cut).collect())
    }

    /// Per relay, its history sessions that ended `refused_age`, `refused_auth` or `refused_size`, in order of
    /// `t_to` and start. A refused revisit is none: its top is the clock, so all of history would lie below it.
    pub async fn refused(&self) -> Result<BTreeMap<RelayId, Vec<Refused>>, Error> {
        let rows: Vec<(u32, u8, u8, u64, i64, i64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, toUInt8(status), toUInt8(method), t_to, toUnixTimestamp64Milli(started), \
                   toUnixTimestamp64Milli(ended) FROM sessions FINAL \
                 WHERE {HISTORY} AND NOT {REVISIT} \
                   AND status IN ('refused_age', 'refused_auth', 'refused_size') \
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
    /// the class probe, step 4 (docs/spec/collect.md#class). A kind with versions too: a relay can be known by such ids
    /// alone. An imported sighting is no proof that the relay served the id here, and no probe samples a restricted kind
    /// (docs/spec/collect.md#restricted, rule 1). `None`: the relay has no such sighting. The statement reads
    /// `sightings` backwards on its key order from `until` and stops at the first match; the skip index `relay_set`
    /// passes the granules without a row of `relay`, so a relay with no sighting costs the read of the index alone.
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

    /// The ids of `sightings` with `created_at` in `window` that this installation got (`src = 0`) from other relays and
    /// never from `relay`, each with its kind, `created_at` and the number of relays that gave it, the most replicated
    /// first, at most `limit`. Only ids of the kinds that a sample asks (`CHECKED`): kind 1059 and the versions of a
    /// profile, which clients send to many relays, would fill the most replicated first. Ties are in the
    /// order of a hash of the id under `seed`, so the cut at `limit` is one that the relay cannot guess, as the sample
    /// itself (docs/spec/collect.md#spot-checks). The statement groups the window in the key order of `sightings`, so
    /// it holds one id at a time and the `limit` best; it reads every sighting of the window.
    pub async fn held_elsewhere(
        &self,
        relay: RelayId,
        window: Window,
        limit: u32,
        seed: u64,
    ) -> Result<Vec<Held>, Error> {
        let rows: Vec<HeldRow> = self
            .clickhouse()
            .query(&format!(
                "SELECT id, any(kind) AS held_kind, created_at, toUInt32(uniqExact(relay)) AS copies FROM sightings \
                 WHERE created_at >= ? AND created_at < ? AND src = 0 AND {CHECKED} \
                 GROUP BY created_at, id HAVING countIf(relay = ?) = 0 \
                 ORDER BY copies DESC, sipHash64(id, toUInt64(?)) LIMIT ? \
                 SETTINGS optimize_aggregation_in_order = 1",
            ))
            .bind(window.t_from)
            .bind(window.t_to)
            .bind(RESTRICTED.map(|k| k.0))
            .bind(relay.0)
            .bind(seed)
            .bind(limit)
            .fetch_all()
            .await
            .map_err(ch_error("read the ids held elsewhere"))?;
        Ok(rows
            .into_iter()
            .map(|r| Held {
                id: EventId(r.id),
                kind: Kind(r.held_kind),
                created_at: r.created_at,
                copies: r.copies,
            })
            .collect())
    }

    /// Those of `ids`, each with its `created_at`, that `relay` gave this installation (`src = 0`) at `by_ms` or before,
    /// with their kinds. One that `sightings` does not hold of the relay is not in the answer. The statement names the
    /// seconds of the ids, so it reads the key head of those seconds alone; none for no id.
    pub async fn given_by(
        &self,
        relay: RelayId,
        ids: &[(u64, EventId)],
        by_ms: i64,
    ) -> Result<Vec<(u64, EventId, Kind)>, Error> {
        let asked: HashSet<&(u64, EventId)> = ids.iter().collect();
        let mut seconds: Vec<u64> = ids.iter().map(|(at, _)| *at).collect();
        seconds.sort_unstable();
        seconds.dedup();
        let mut held = Vec::with_capacity(ids.len());
        for seconds in seconds.chunks(SECONDS) {
            let rows: Vec<KindRow> = self
                .clickhouse()
                .query(
                    "SELECT created_at, id, any(kind) AS held_kind FROM sightings \
                     WHERE created_at IN ? AND relay = ? AND src = 0 GROUP BY created_at, id \
                     HAVING min(first_seen) <= fromUnixTimestamp64Milli(toInt64(?)) \
                     ORDER BY created_at, id SETTINGS optimize_aggregation_in_order = 1",
                )
                .bind(seconds)
                .bind(relay.0)
                .bind(by_ms)
                .fetch_all()
                .await
                .map_err(ch_error("read the kinds of the ids of a relay"))?;
            let rows = rows
                .into_iter()
                .map(|r| (r.created_at, EventId(r.id), Kind(r.held_kind)));
            held.extend(rows.filter(|(at, id, _)| asked.contains(&(*at, *id))));
        }
        Ok(held)
    }

    /// The closed `req` and `neg` sessions of `relay` that ended at or after `since` and are not a live recovery
    /// (docs/spec/collect.md#live, "The session of a recovery"), in the order of their end: what the rules "3 in a row"
    /// and "Depth limit" read since the last probe (docs/spec/collect.md#spot-checks). The rows whose window [`ASKED`]
    /// does not know are counted in one log line: collect writes `since` and `until` into the filter of each history
    /// session. The statement reads the rows of one relay, by the key of `sessions`.
    pub async fn history_ends(
        &self,
        relay: RelayId,
        since: SystemTime,
    ) -> Result<Vec<HistoryEnd>, Error> {
        type Raw = (u8, u8, u64, u64, i64, bool);
        let rows: Vec<Raw> = self
            .clickhouse()
            .query(&format!(
                "WITH {ASKED} AS asked \
                 SELECT toUInt8(method), toUInt8(status), asked.1, asked.2, toUnixTimestamp64Milli(ended) AS ended_ms, \
                   {REVISIT} \
                 FROM sessions FINAL WHERE relay = ? AND {HISTORY} AND status != 'open' AND ended_ms >= ? \
                 ORDER BY ended_ms, id"
            ))
            .bind(relay.0)
            .bind(unix_ms(since))
            .fetch_all()
            .await
            .map_err(ch_error("read the history ends of a relay"))?;
        let mut out = Vec::with_capacity(rows.len());
        let mut bad = 0_usize;
        for (method, status, t_from, t_to, ended_ms, revisit) in rows {
            // The statement reads only the two methods (`req` 2, `neg` 3) and closed statuses.
            let method = match method {
                2 => Method::Req,
                3 => Method::Neg,
                _ => continue,
            };
            let Ok(status) = Status::try_from(status) else {
                continue;
            };
            let asked = Window { t_from, t_to };
            if asked.is_empty() {
                bad += 1;
            }
            out.push(HistoryEnd {
                method,
                status,
                asked,
                ended: u64::try_from(ended_ms.div_euclid(1000)).unwrap_or(0),
                revisit,
            });
        }
        if bad > 0 {
            tracing::warn!(
                relay_id = relay.0,
                rows = bad,
                "history sessions with no written window and no `since` and `until` in `filter`"
            );
        }
        Ok(out)
    }

    /// Per relay, its newest closed revisit that ended at or after `since`. One whose filter names no window below its
    /// `t_to` is not in it.
    pub async fn revisits(&self, since: SystemTime) -> Result<BTreeMap<RelayId, Revisited>, Error> {
        type Raw = (u32, u8, u64, u64, u64, i64, i64);
        let rows: Vec<Raw> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, toUInt8(status), JSONExtractUInt(filter, 'since') AS since, t_from, t_to, \
                   toUnixTimestamp64Milli(started) AS started_ms, toUnixTimestamp64Milli(ended) AS ended_ms \
                 FROM sessions FINAL \
                 WHERE {HISTORY} AND {REVISIT} AND status != 'open' AND ended_ms >= ? \
                   AND JSONHas(filter, 'since') AND since < t_to \
                 ORDER BY relay, started_ms DESC, id DESC LIMIT 1 BY relay"
            ))
            .bind(unix_ms(since))
            .fetch_all()
            .await
            .map_err(ch_error("read the last revisits"))?;
        let second = |ms: i64| u64::try_from(ms.div_euclid(1000)).unwrap_or(0);
        let row = |(relay, status, since, t_from, t_to, started_ms, ended_ms): Raw| {
            Some((
                RelayId(relay),
                Revisited {
                    status: Status::try_from(status).ok()?,
                    asked: Window {
                        t_from: since,
                        t_to,
                    },
                    written: Window { t_from, t_to },
                    started: second(started_ms),
                    ended: second(ended_ms),
                },
            ))
        };
        Ok(rows.into_iter().filter_map(row).collect())
    }

    /// Per relay and month, the sums of `found`, `bytes` and `pages` of its closed history sessions and their number:
    /// what history has received (docs/spec/data.md#sessions). No revisit counts: it asks again what live or history
    /// brought. A month is the partition of rule 2 of
    /// docs/spec/collect.md#scheduler, as `events` names it: 0 before 2020, 1 from 2040, else `YYYYMM` of the UTC
    /// month. A session counts in the month of `t_to − 1`, the top second that it asked: that is the month of `t_from`
    /// for a window that covers a second, as a history window lies in one month, and the month asked for a session that
    /// covered nothing, whose final row sets `t_from = t_to`, the start of the next month when it asked a whole month.
    /// `FINAL`: an open row and its final row count once. One statement over all of `sessions`, as `covered`.
    pub async fn history_sums(
        &self,
    ) -> Result<BTreeMap<RelayId, BTreeMap<u32, HistorySum>>, Error> {
        type Raw = (u32, u32, u64, u64, u64, u64);
        // The sums have no alias: with `sum(found) AS found`, the `found` in it would name the alias.
        let rows: Vec<Raw> = self
            .clickhouse()
            .query(&format!(
                "WITH if(t_to = 0, 0, t_to - 1) AS top \
                 SELECT relay, toUInt32(multiIf(top < 1577836800, 0, top >= 2208988800, 1, \
                     toYYYYMM(toDateTime(least(top, 4294967295), 'UTC')))) AS month, \
                   toUInt64(least(sum(toUInt128(found)), toUInt128(18446744073709551615))), \
                   toUInt64(least(sum(toUInt128(bytes)), toUInt128(18446744073709551615))), \
                   toUInt64(least(sum(toUInt128(pages)), toUInt128(18446744073709551615))), \
                   count() \
                 FROM sessions FINAL WHERE {HISTORY} AND NOT {REVISIT} AND status != 'open' \
                 GROUP BY relay, month ORDER BY relay, month"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the history sums"))?;
        let mut out: BTreeMap<RelayId, BTreeMap<u32, HistorySum>> = BTreeMap::new();
        for (relay, month, found, bytes, pages, sessions) in rows {
            out.entry(RelayId(relay)).or_default().insert(
                month,
                HistorySum {
                    found,
                    bytes,
                    pages,
                    sessions,
                },
            );
        }
        Ok(out)
    }

    /// Per relay with one, the `bytes` of its sessions of every method that ended in the 24 h up to `at`, both ends
    /// in: the order of history credit (docs/spec/collect.md#scheduler, rule 3). The sum stops at `u64::MAX`.
    pub async fn served(&self, at: SystemTime) -> Result<BTreeMap<RelayId, u64>, Error> {
        let to_ms = unix_ms(at);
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
