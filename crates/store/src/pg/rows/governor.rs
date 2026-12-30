//! `governor`: the one row of the governor, upserted by collect every 10 s. maintain and the import read it before
//! each heavy step; `status` reads it with ClickHouse down (docs/spec/flow.md#governor, docs/spec/flow.md#status).

use std::time::{Duration, SystemTime};

use tokio_postgres::GenericClient;

use super::role_status::UNCLEAN;
use super::{Json, get, json_text, text_enum};
use crate::coordination::COLLECT;
use crate::coverage::unix_ms;
use crate::governor::ROW_FRESH;
use crate::{Error, pg_error};

text_enum! {
    /// The live readers.
    Live {
        Reading = "reading",
        Closed = "closed",
    }
}

text_enum! {
    /// The go-ahead of bulk work. `days`: past the history guard, that of the daily statistics alone.
    Bulk {
        MayStart = "may_start",
        Days = "days",
        Pause = "pause",
        Stop = "stop",
    }
}

text_enum! {
    /// The disk guard (docs/spec/flow.md#disk).
    Guard {
        None = "none",
        History = "history",
        Collection = "collection",
    }
}

/// The row, without its key `id = 1`.
#[derive(Clone, Debug, PartialEq)]
pub struct Governor {
    pub at: SystemTime,
    /// History credit, bytes.
    pub credit: i64,
    pub cap: i64,
    pub live: Live,
    pub bulk: Bulk,
    pub guard: Guard,
    /// The signals P, M and L of docs/spec/flow.md.
    pub p: Option<f32>,
    pub m: Option<f32>,
    pub l: Option<f32>,
    /// Engine `DelayedInserts`, last value.
    pub delayed: i64,
    /// Engine `RejectedInserts`, last value.
    pub rejected: i64,
    pub disk_free: i64,
    pub wanted: i64,
    /// The reason of the last change.
    pub reason: String,
    /// The stage summary of `status collect`: `transfer` and `store` from the governor, `collect` from the tick of
    /// collect.
    pub stages: serde_json::Value,
}

impl Governor {
    /// `disk_free_min` of the tick, in bytes; `None` when the row does not hold it.
    pub fn disk_free_min(&self) -> Option<u64> {
        self.stages["store"]["disk_free_min_bytes"].as_u64()
    }

    /// Whether collect runs at `now`: its part of the row is fresh (docs/spec/flow.md#governor). A collect that stopped
    /// leaves its last socket states in the rows.
    pub fn collect_runs(&self, now: SystemTime) -> bool {
        let part = self.stages.get("collect");
        let ticked = part.and_then(|part| part.get("at_ms")?.as_i64());
        let fresh = i64::try_from(ROW_FRESH.as_millis()).unwrap_or(i64::MAX);
        ticked.is_some_and(|at| unix_ms(now).saturating_sub(at) <= fresh)
    }
}

/// Writes the row: the first call inserts it, every later call replaces every column, but for the `collect` part of
/// `stages`: a `stages` without that key keeps the part of the row, so the tick of a governor that no collect feeds
/// leaves the last state of collect (docs/spec/flow.md#status). One statement: no reader sees the row without it. When
/// the new or the stored `stages` is no JSON object, the new one replaces the column whole, so the column is never
/// NULL.
pub async fn upsert(c: &impl GenericClient, g: &Governor) -> Result<(), Error> {
    let stages = json_text(Some(&g.stages));
    c.execute(
        "INSERT INTO governor (id, at, credit, cap, live, bulk, guard, p, m, l, delayed, rejected, \
           disk_free, wanted, reason, stages) \
         VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15::text::jsonb) \
         ON CONFLICT (id) DO UPDATE SET at = EXCLUDED.at, credit = EXCLUDED.credit, cap = EXCLUDED.cap, \
           live = EXCLUDED.live, bulk = EXCLUDED.bulk, guard = EXCLUDED.guard, \
           p = EXCLUDED.p, m = EXCLUDED.m, l = EXCLUDED.l, delayed = EXCLUDED.delayed, \
           rejected = EXCLUDED.rejected, disk_free = EXCLUDED.disk_free, wanted = EXCLUDED.wanted, \
           reason = EXCLUDED.reason, \
           stages = CASE WHEN jsonb_typeof(EXCLUDED.stages) = 'object' AND NOT EXCLUDED.stages ? 'collect' \
                      AND jsonb_typeof(governor.stages) = 'object' AND governor.stages ? 'collect' \
                    THEN EXCLUDED.stages || jsonb_build_object('collect', governor.stages -> 'collect') \
                    ELSE EXCLUDED.stages END",
        &[
            &g.at,
            &g.credit,
            &g.cap,
            &g.live.as_str(),
            &g.bulk.as_str(),
            &g.guard.as_str(),
            &g.p,
            &g.m,
            &g.l,
            &g.delayed,
            &g.rejected,
            &g.disk_free,
            &g.wanted,
            &g.reason,
            &stages,
        ],
    )
    .await
    .map_err(pg_error("upsert the governor row"))?;
    Ok(())
}

/// The part of collect says that its operator stopped it, with the values of its last tick. The next tick of collect
/// writes a new part.
pub async fn stop_collect(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "UPDATE governor SET stages = jsonb_set(stages, '{collect,stopped}', 'true') WHERE stages ? 'collect'",
        &[],
    )
    .await
    .map_err(pg_error("write the stop of collect into the governor row"))?;
    Ok(())
}

/// A start of collect at `at_ms`: a part that says `stopped` says when collect started in its place, so the part of a
/// start that fails grows old and `RoleDown` judges it. Any other part stays as it is, and the start is one after a run
/// with no clean stop, as in `role_status::start`.
pub async fn start_collect(c: &impl GenericClient, at_ms: i64, counts: bool) -> Result<(), Error> {
    let at = SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).unwrap_or(0));
    c.execute(
        &format!(
            "WITH ended AS (SELECT coalesce(stages #> '{{collect,stopped}}' = 'true', false) \
                              OR coalesce(stages #> '{{collect,started_ms}}' = to_jsonb($3::bigint), false) \
                              OR NOT $4 AS clean \
                            FROM governor WHERE stages ? 'collect'), \
               started AS (UPDATE governor SET stages = \
                             jsonb_set(stages #- '{{collect,stopped}}', '{{collect,started_ms}}', to_jsonb($3::bigint)) \
                           WHERE stages #> '{{collect,stopped}}' = 'true') \
             {UNCLEAN}"
        ),
        &[&COLLECT, &at, &at_ms, &counts],
    )
    .await
    .map_err(pg_error("write the start of collect into the governor row"))?;
    Ok(())
}

/// The row, or `None` before the first upsert. A reader treats a row older than 30 s as "no headroom".
pub async fn read(c: &impl GenericClient) -> Result<Option<Governor>, Error> {
    let at = "read the governor row";
    let row = c
        .query_opt(
            "SELECT at, credit, cap, live, bulk, guard, p, m, l, delayed, rejected, disk_free, wanted, \
               reason, stages FROM governor WHERE id = 1",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    let Some(r) = row else { return Ok(None) };
    Ok(Some(Governor {
        at: get(&r, 0, at)?,
        credit: get(&r, 1, at)?,
        cap: get(&r, 2, at)?,
        live: get(&r, 3, at)?,
        bulk: get(&r, 4, at)?,
        guard: get(&r, 5, at)?,
        p: get(&r, 6, at)?,
        m: get(&r, 7, at)?,
        l: get(&r, 8, at)?,
        delayed: get(&r, 9, at)?,
        rejected: get(&r, 10, at)?,
        disk_free: get(&r, 11, at)?,
        wanted: get(&r, 12, at)?,
        reason: get(&r, 13, at)?,
        stages: get::<Json>(&r, 14, at)?.0,
    }))
}
