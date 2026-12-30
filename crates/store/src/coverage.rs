//! What the history of each relay holds, as collect's scheduler reads it from `sessions FINAL`: its coverage, once at the
//! start (`history`), the sums of its closed history sessions per month (docs/spec/data.md#sessions), the
//! history ends of a relay since its probe (docs/spec/collect.md#spot-checks, "3 in a row" and "Depth limit"), and the
//! last revisit of each relay (docs/spec/collect.md#recent-walk); and
//! from `sightings`, the newest id that a relay served, which its class probe asks for (docs/spec/collect.md#class),
//! the ids held elsewhere, which the spot check "absence of ids held elsewhere" and probe step 4 ask, and the kinds of
//! the ids that a relay gave and a session claims absent (docs/spec/collect.md#spot-checks). Each read here is one statement, but that of the
//! kinds, one for each 10,000 ids, with the ClickHouse user of the store: `collect` in the role. The targets of the
//! deletion requests that a relay gave, which the spot check "deletion" asks, are in `deletion`; the versions that no
//! newer one replaced, in `versions`; the denominators of a
//! count, for the readers of the statistics, in `denominators`; those of a count of any time now in `window`. And from
//! `relay_day`, what each relay gave on the last closed day, for the order in which collect connects.

mod causes;
mod deletion;
mod denominators;
mod history;
mod versions;
mod window;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::SystemTime;

use bigbrotr_core::policy::{RESTRICTED, Removed};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
pub(crate) use bigbrotr_core::unix_ms;
use bigbrotr_core::{Access, EventId, Kind, Method, RelayId, Window};
use serde::Deserialize;

use crate::ops::prune::Select;
use crate::pg::Again;
use crate::pg::rows::relay_status;
use crate::writer::unseen;
use crate::{Error, Store, ch_error};

pub use deletion::{Given, GivenBefore, Target, is_old, place};
pub use denominators::{Count, Denominators, denominators, weighed};
pub use history::{Closed, Coverage, History, Pace, Received, Refused, gaps};
pub(crate) use history::{Note, Row};
pub use window::{CoverageAt, Covered};

/// A `req` or `neg` session that is history, not a live recovery: a recovery asks up to its start, so its `t_to`
/// (`until` + 1) is above its started second (`net::actor`, `subscribe`), and a history window ends at or below the
/// clock of the plan, before the session starts (docs/spec/collect.md#history-asks: a live recovery is no history
/// session). In `Int128`: `t_to` × 1000 does not fit in 64 bits for every stored value.
pub const HISTORY: &str =
    "method IN ('req', 'neg') AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started)";

/// A revisit of the recent window, by the note of its `filter` (docs/spec/collect.md#sessions). It is no part of the
/// history of its relay: it stops nothing and counts in no sum, and only what it covers history does not ask again. No
/// window and no clock tells it apart: a revisit that a relay refused in a live gap has its top inside the window of the
/// recovery that follows.
pub const REVISIT: &str = "JSONExtractBool(filter, 'revisit')";

/// A session that asked the present state of people alone, below the bottom of history (docs/spec/collect.md#present-state):
/// it is no pass over the ids of a month.
const PRESENT: &str = "JSONExtractBool(filter, 'present')";

/// A session of a window that the operator asked (`relay sync`, docs/spec/collect.md#relay-sync), by the note of its
/// `filter`: a part of the history of its relay, but no word of where that begins.
pub const SYNC: &str = "JSONExtractBool(filter, 'sync')";

/// A session whose window is asked again: its refusal for AUTH stops no history (docs/spec/collect.md#sessions, the key
/// `retry` of `filter`).
const RETRY: &str = "JSONExtractBool(filter, 'retry')";

/// Up to which arrival of a deletion request a session asked the targets of its relay, Unix milliseconds; 0: it asked none
/// (docs/spec/collect.md#sessions, the key `targets_to` of `filter`).
const TARGETS_TO: &str = "JSONExtractInt(filter, 'targets_to')";

/// An audit of a month that history covered, by the note of its `filter` (docs/spec/collect.md#audit): a revisit too.
const AUDIT: &str = "JSONExtractBool(filter, 'audit')";

/// A walk of the kinds that joined a list of its relay, by the note of its `filter` (docs/spec/collect.md#joined-kinds): it
/// claims no window.
const JOINED: &str = "JSONHas(filter, 'joined')";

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

/// One row of the statement of `given_ids`.
#[derive(clickhouse::Row, Deserialize)]
struct GivenId {
    relay: u32,
    largest: [u8; 32],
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

impl From<HeldRow> for Held {
    fn from(r: HeldRow) -> Held {
        Held {
            id: EventId(r.id),
            kind: Kind(r.held_kind),
            created_at: r.created_at,
            copies: r.copies,
        }
    }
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

impl Store {
    /// The events that each relay gave on the last closed day and that are dated that day, so a history that came on
    /// it does not count (docs/spec/collect.md#limits, "The order of the turns"). Empty before the first closed day and
    /// with provenance off; a relay that gave none is not here.
    pub async fn gave_last_day(&self) -> Result<HashMap<RelayId, u64>, Error> {
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(
                "WITH (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'relay_day') AS last \
                 SELECT relay, sum(n) FROM relay_day FINAL WHERE day = toDate(last) AND ins = last \
                 GROUP BY relay HAVING sum(n) > 0",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the events of the last day by relay"))?;
        Ok(rows.into_iter().map(|(r, n)| (RelayId(r), n)).collect())
    }

    /// The bytes that each relay sends live in a day (docs/spec/flow.md#live-cap): the mean of the last 7 days in which it
    /// was live, of its closed live sessions of the last 90 days. A session that a kill cut has no count, so it says
    /// nothing: every other one has the bytes of its `EOSE` at least. A relay that was live for less than an hour is not
    /// here.
    pub async fn live_day_bytes(&self) -> Result<HashMap<RelayId, u64>, Error> {
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(
                "SELECT relay, toUInt64(sum(bytes) * 86400 / sum(s)) FROM ( \
                   SELECT relay, bytes, ended, dateDiff('second', started, ended) AS s, \
                     max(ended) OVER (PARTITION BY relay) AS last \
                   FROM sessions FINAL \
                   WHERE method = 'live' AND status != 'open' AND bytes > 0 AND started >= now() - INTERVAL 90 DAY) \
                 WHERE ended > last - INTERVAL 7 DAY GROUP BY relay HAVING sum(s) >= 3600",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the live bytes of each relay"))?;
        Ok(rows.into_iter().map(|(r, n)| (RelayId(r), n)).collect())
    }

    /// One id that each relay gave here at the second of its `given_at` (docs/spec/collect.md#class, step 4), the largest of
    /// several; `None`: the record holds none there now, as after a removal. An imported sighting is no proof that the relay
    /// served the id here, one behind AUTH none that it serves it to every reader (`unseen`), and no probe asks a restricted
    /// kind (docs/spec/collect.md#restricted, rule 1). One statement for all relays, and one more for each `SECONDS` of
    /// them: it names the seconds, so it reads the key head of those alone.
    pub async fn given_ids(&self) -> Result<HashMap<RelayId, Option<EventId>>, Error> {
        let given = self
            .postgres_run(Again::Always, relay_status::given)
            .await?;
        let mut ids: HashMap<RelayId, Option<EventId>> =
            given.iter().map(|(relay, _)| (*relay, None)).collect();
        for part in given.chunks(SECONDS) {
            let seconds: Vec<u64> = part.iter().map(|(_, at)| *at).collect();
            let pairs: Vec<(u64, u32)> = part.iter().map(|(relay, at)| (*at, relay.0)).collect();
            let rows: Vec<GivenId> = self
                .clickhouse()
                .query(
                    "SELECT relay, max(id) AS largest FROM sightings \
                     WHERE created_at IN ? AND (created_at, relay) IN ? AND src = 0 AND kind NOT IN ? \
                       AND NOT has(?, toInt8(method)) GROUP BY relay",
                )
                .bind(seconds)
                .bind(pairs)
                .bind(RESTRICTED.map(|k| k.0))
                .bind(unseen(Access::Anon))
                .fetch_all()
                .await
                .map_err(ch_error("read an id that each relay gave"))?;
            ids.extend(
                rows.iter()
                    .map(|r| (RelayId(r.relay), Some(EventId(r.largest)))),
            );
        }
        Ok(ids)
    }

    /// The relays that gave this installation an id (`src = 0`) of each of `months`, of any kind and to any session. It
    /// reads two narrow columns of these partitions, as no statistic has this by the address that gave the id.
    pub async fn given_in(&self, months: &[Partition]) -> Result<Vec<(RelayId, Partition)>, Error> {
        let of: BTreeMap<u32, Partition> = months.iter().map(|m| (m.value(), *m)).collect();
        let ids: Vec<String> = of.keys().map(u32::to_string).collect();
        let rows: Vec<(u32, u32)> = self
            .clickhouse()
            .query(
                "SELECT relay, toUInt32(_partition_id) AS month FROM sightings WHERE src = 0 AND _partition_id IN ? \
                 GROUP BY relay, month",
            )
            .bind(ids)
            .fetch_all()
            .await
            .map_err(ch_error("read which relays gave something of a month"))?;
        let month = |(relay, month)| Some((RelayId(relay), *of.get(&month)?));
        Ok(rows.into_iter().filter_map(month).collect())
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
        Ok(rows.into_iter().map(Held::from).collect())
    }

    /// The ids of `held_elsewhere` for no relay in particular: of the ids of `window` that this installation got from
    /// any relay, the `most` most replicated of each stretch of `every_s` seconds. The statement groups the window in the
    /// key order of `sightings`, one id at a time, and holds the `most` best of each stretch: the settings stand at its end,
    /// for the engine takes none of them from a subquery.
    pub async fn most_held(
        &self,
        window: Window,
        (most, every_s): (usize, u64),
        seed: u64,
    ) -> Result<Vec<Held>, Error> {
        let rows: Vec<HeldRow> = self
            .clickhouse()
            .query(&format!(
                "SELECT best.3 AS id, best.4 AS held_kind, best.5 AS created_at, toUInt32(-best.1) AS copies FROM ( \
                   SELECT arrayJoin(groupArraySorted({most})( \
                     (-toInt64(n), sipHash64(id, toUInt64(?)), id, held_kind, created_at))) AS best \
                   FROM (SELECT id, any(kind) AS held_kind, created_at, uniqExact(relay) AS n FROM sightings \
                     WHERE created_at >= ? AND created_at < ? AND src = 0 AND {CHECKED} GROUP BY created_at, id) \
                   GROUP BY intDiv(created_at, ?)) \
                 SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000",
            ))
            .bind(seed)
            .bind(window.t_from)
            .bind(window.t_to)
            .bind(RESTRICTED.map(|k| k.0))
            .bind(every_s)
            .fetch_all()
            .await
            .map_err(ch_error("read the most replicated ids"))?;
        Ok(rows.into_iter().map(Held::from).collect())
    }

    /// Those of `ids`, each with its `created_at`, that `relay` gave this installation (`src = 0`) at `by_ms` or before,
    /// with their kinds: to a session of `access`, as an anonymous one says nothing of what only an authenticated one got.
    /// One that `sightings` does not hold of the relay is not in the answer. The statement names the seconds of the ids, so
    /// it reads the key head of those seconds alone; none for no id.
    pub async fn given_by(
        &self,
        relay: RelayId,
        ids: &[(u64, EventId)],
        by_ms: i64,
        access: Access,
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
                     WHERE created_at IN ? AND relay = ? AND src = 0 AND NOT has(?, toInt8(method)) \
                     GROUP BY created_at, id \
                     HAVING min(first_seen) <= fromUnixTimestamp64Milli(toInt64(?)) \
                     ORDER BY created_at, id SETTINGS optimize_aggregation_in_order = 1",
                )
                .bind(seconds)
                .bind(relay.0)
                .bind(unseen(access))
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
        type Raw = (u8, u8, u64, u64, i64, bool, bool);
        let rows: Vec<Raw> = self
            .clickhouse()
            .query(&format!(
                "WITH {ASKED} AS asked \
                 SELECT toUInt8(method), toUInt8(status), asked.1, asked.2, toUnixTimestamp64Milli(ended) AS ended_ms, \
                   {REVISIT}, toBool({JOINED}) \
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
        for (method, status, t_from, t_to, ended_ms, revisit, joined) in rows {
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
            if asked.is_empty() && !joined {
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

    /// The passes over the months of `bottoms`, the first seconds that history asks of each, by the audits and the
    /// NIP-77 sessions of history that ended at or after `since` (docs/spec/collect.md#audit-schedule): one that ended
    /// `ok` and compared the set of its relay down to that second or below it, or that the relay refused and that asked
    /// that month alone. Per relay and bottom the start of the newest, in Unix seconds.
    pub async fn compared_since(
        &self,
        since: SystemTime,
        bottoms: &[u64],
    ) -> Result<Vec<(RelayId, u64, u64)>, Error> {
        let rows: Vec<(u32, u64, u32)> = self
            .clickhouse()
            .query(&format!(
                "WITH CAST(? AS Array(UInt64)) AS bottoms, {ASKED} AS asked, \
                   arrayMax(arrayFilter(b -> b <= asked.1, bottoms)) AS first, \
                   arrayMax(arrayFilter(b -> b < asked.2, bottoms)) AS last \
                 SELECT relay, \
                   arrayJoin(arrayFilter(b -> if(status = 'ok', t_from <= b AND b < t_to, b = first AND b = last), bottoms)) \
                     AS bottom, \
                   toUnixTimestamp(max(started)) \
                 FROM sessions FINAL \
                 WHERE method = 'neg' AND ended >= fromUnixTimestamp64Milli(?) AND ({AUDIT} OR NOT {REVISIT}) \
                   AND NOT {PRESENT} AND NOT {SYNC} \
                   AND (status = 'ok' AND t_from < t_to OR status IN ('refused_age', 'refused_auth', 'refused_size')) \
                 GROUP BY relay, bottom"
            ))
            .bind(bottoms)
            .bind(unix_ms(since))
            .fetch_all()
            .await
            .map_err(ch_error("read the last audits"))?;
        let row = |(relay, bottom, started)| (RelayId(relay), bottom, u64::from(started));
        Ok(rows.into_iter().map(row).collect())
    }

    /// The audits that ended `ok` at or after `since` and stopped above each of `bottoms`, the oldest first: the relay, the
    /// window that each covered and its start, in Unix seconds. They are the parts of the passes that did not end.
    pub async fn audited_parts(
        &self,
        since: SystemTime,
        bottoms: &[u64],
    ) -> Result<Vec<(RelayId, Window, u64)>, Error> {
        let rows: Vec<(u32, u64, u64, u32)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, t_from, t_to, toUnixTimestamp(started) FROM sessions FINAL \
                 WHERE method = 'neg' AND status = 'ok' AND t_from < t_to \
                   AND ended >= fromUnixTimestamp64Milli(?) AND {AUDIT} AND NOT has(CAST(? AS Array(UInt64)), t_from) \
                 ORDER BY sessions.started, id"
            ))
            .bind(unix_ms(since))
            .bind(bottoms)
            .fetch_all()
            .await
            .map_err(ch_error("read the parts of the last audits"))?;
        let row = |(relay, t_from, t_to, started)| {
            (RelayId(relay), Window { t_from, t_to }, u64::from(started))
        };
        Ok(rows.into_iter().map(row).collect())
    }

    /// The partitions whose events a prune took by whole months, and the partition below which one took events by their
    /// kind, 0 for none (docs/spec/data.md#prune): history does not ask these seconds again, and a comparison of ids there
    /// would bring back what went.
    pub async fn pruned_partitions(&self) -> Result<(HashSet<u32>, u32), Error> {
        let (months, below): (Vec<u32>, u32) = self
            .clickhouse()
            .query(
                "SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')), \
                   maxIf(if(JSONHas(arg, 'before'), toUInt32(JSONExtractUInt(arg, 'before')), \
                            toYYYYMM(addMonths(toDate(at, 'UTC'), 1))), what = 'kind') \
                 FROM prune_log FINAL",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the months that a prune took"))?;
        Ok((months.into_iter().collect(), below))
    }

    /// The events that a `prune` by author or by id took (docs/spec/data.md#stays-removed): of a row in any state, as the
    /// row is there before the first of them goes.
    pub async fn removed(&self) -> Result<Removed, Error> {
        let rows: Vec<(String, String, u32)> = self
            .clickhouse()
            .query(
                "SELECT toString(what), arg, toUnixTimestamp(at) FROM prune_log FINAL \
                 WHERE what IN ('author', 'id')",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read what a prune took by name"))?;
        let mut removed = Removed::default();
        for (what, arg, at) in rows {
            match Select::parse(&what, &arg) {
                Some(Select::Author(author)) => {
                    let last = removed.authors.entry(author).or_default();
                    *last = u64::from(at).max(*last);
                }
                Some(Select::Id(id)) => _ = removed.ids.insert(id),
                Some(Select::Kind { .. }) | None => {}
            }
        }
        Ok(removed)
    }

    /// The start of the gap of each of `relays` that no live session ever read, in Unix milliseconds: the top of the newest
    /// window that a session of its history or a revisit covered, as from there on nobody asked it
    /// (docs/spec/collect.md#first-live), or its `pos` when that is earlier. A window of the operator says nothing of the
    /// time below it. Each is the `pos` of its relay from here on, so before the first live row: a kill between that row and
    /// the answer of the recovery leaves the gap where the next start reads it.
    pub async fn first_gaps(&self, relays: &[RelayId]) -> Result<HashMap<RelayId, i64>, Error> {
        let relays: Vec<u32> = relays.iter().map(|r| r.0).collect();
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, max(t_to) FROM sessions \
                 WHERE has(CAST(? AS Array(UInt32)), relay) AND relay NOT IN (SELECT relay FROM sessions WHERE method = 'live') \
                   AND {HISTORY} AND NOT {SYNC} AND status != 'open' AND t_from < t_to \
                 GROUP BY relay"
            ))
            .bind(relays)
            .fetch_all()
            .await
            .map_err(ch_error("read what history covered before live"))?;
        let ms = |top: u64| i64::try_from(top.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let tops: Vec<(RelayId, i64)> = rows
            .iter()
            .map(|(r, top)| (RelayId(*r), ms(*top)))
            .collect();
        self.open_gaps(&tops).await
    }

    /// Per relay, its newest closed revisit of the recent window that ended at or after `since`: no audit, and no walk of the
    /// kinds that joined a list. One whose
    /// filter names no window below its `t_to` is not in it, and one whose window is asked again (`RETRY`) is as one never
    /// asked.
    pub async fn revisits(&self, since: SystemTime) -> Result<BTreeMap<RelayId, Revisited>, Error> {
        type Raw = (u32, u8, u64, u64, u64, i64, i64);
        let rows: Vec<Raw> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, toUInt8(status), JSONExtractUInt(filter, 'since') AS since, t_from, t_to, \
                   toUnixTimestamp64Milli(started) AS started_ms, toUnixTimestamp64Milli(ended) AS ended_ms \
                 FROM sessions FINAL \
                 WHERE {HISTORY} AND {REVISIT} AND NOT {AUDIT} AND NOT {JOINED} AND NOT {RETRY} AND status != 'open' AND ended_ms >= ? \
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
}
