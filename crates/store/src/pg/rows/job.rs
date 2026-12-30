//! `job`: the runs and the positions of the jobs, by name (docs/spec/data.md#postgresql). A name has at most one
//! `queued` row (the index `job_queued`), so two writers at once queue one row and neither fails. The newest row of a
//! name is the one with the largest id.
//!
//! The facts of the backup rules are here too, as doors of `Coordination`: maintain reads them at each tick
//! (docs/spec/flow.md#alerts), and `crates/bigbrotr` holds no PostgreSQL client (docs/spec/code.md#dependency-rules,
//! rule 7).

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::time::SystemTime;

use bigbrotr_core::doc::{FailedWhy, every_key_required};
use bigbrotr_core::session::Status;
use bigbrotr_core::{RelayId, Window, unix_ms};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use super::open_epoch::BodyWriter;
use super::{get, json, text_enum};
use crate::coordination::{Coordination, end as end_read, read_only};
use crate::pg::Again;
use crate::{Error, Store, pg_error};

/// The job of the commands that hold the job lock `backup` (docs/spec/deploy.md#backup, "One writer at the target").
pub const BACKUP: &str = "backup";
/// `args.by` of the row of a backup run. `backup verify` writes a row `backup` too, and its end is no backup.
pub const BACKUP_RUN: &str = "backup run";
pub const BACKUP_VERIFY: &str = "backup verify";

/// The job of the compaction (`ops::compact`), which keeps one row.
pub(crate) const COMPACT: &str = "compact";
/// The key of its checkpoint with the end, Unix ms, of the first of the last runs that each left a partition; absent
/// when the last run left none.
pub(crate) const WAITS_SINCE: &str = "waits_since";

/// The job of `restore`: its row, `done` with `args.id` = the backup, is the mark that `migrate` reads
/// (docs/spec/deploy.md#upgrade).
pub const RESTORE: &str = "restore";
/// The job row whose checkpoint is `Headlines`.
pub const HEADLINE: &str = "headline";
/// What a restore found when it counted the events: one `done` row with `args.events` = the events of the record less
/// those counted before (`seen::counted`), which has the rows of earlier restores; no row when they are equal. And one
/// row for each `prune --import` whose import had counted another number than the events that went (`uncount`).
pub(crate) const RECOUNT: &str = "recount";
/// The first part of the name of a row of `relay sync` (docs/spec/collect.md#relay-sync): `sync:<relay id>:<from>-<to>`.
const SYNC: &str = "sync:";
/// The job of the seed: one `done` row per release whose shipped list was seeded (docs/spec/census.md#sources).
const SEED: &str = "discover:seed";
/// The first characters of the error of a backup that its row keeps.
const ERROR_CHARS: usize = 2_000;
/// The failed proofs that `BackupStatus` names.
const FAILED_SHOWN: i64 = 10;

/// The job row of a statistics table that the job of a month fills: its position is the last insert day of the last run
/// of each month (docs/spec/statistics.md#monthly-hold).
pub fn monthly(table: &str) -> String {
    format!("monthly:{table}")
}

text_enum! {
    State {
        Queued = "queued",
        Running = "running",
        Done = "done",
        Failed = "failed",
        // A run that a check ended before its first write: nothing failed.
        Refused = "refused",
    }
}

/// Queues one row of each name of `names` with `args`, unless one of that name is queued: a queued job has not
/// started, so it reads the record as it is when it runs. One statement, so it is whole or absent.
pub async fn queue(
    c: &impl GenericClient,
    names: &[String],
    args: &serde_json::Value,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO job (name, args, state) SELECT want.name, $2::text::jsonb, 'queued' \
         FROM unnest($1::text[]) AS want (name) ON CONFLICT (name) WHERE state = 'queued' DO NOTHING",
        &[&names, &args.to_string()],
    )
    .await
    .map_err(pg_error("queue the jobs"))?;
    Ok(())
}

/// What stands before the name of a table in the name of the job whose position says why it was not made
/// (docs/spec/statistics.md#failed).
pub const FAILED: &str = "failed:";

/// Why something was not made, since when and how often, in the position of its job `failed:<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub since_ms: i64,
    pub tries: u32,
    pub tried_ms: i64,
    pub why: FailedWhy,
    pub reason: String,
    /// The table that this one reads and that was not made.
    pub waits_for: Option<String>,
    /// The next try, of a job that maintain does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_ms: Option<i64>,
}

impl Failure {
    /// The failure of a try at `now_ms`, after `last`, that of the try before it.
    pub fn after(last: Option<&Failure>, now_ms: i64, (why, reason): (FailedWhy, String)) -> Self {
        Failure {
            since_ms: last.map_or(now_ms, |last| last.since_ms),
            tries: last.map_or(0, |last| last.tries).saturating_add(1),
            tried_ms: now_ms,
            why,
            reason,
            waits_for: None,
            next_ms: None,
        }
    }
}

/// A window of `created_at` that the operator asks of a relay (`relay sync`): its row waits or runs. Only the holder of
/// the collect lock runs it, so a `running` row that it does not know is one that the holder before it left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncRow {
    pub id: i64,
    pub relay: RelayId,
    pub window: Window,
    pub running: bool,
}

/// Queues `window` of `relay`. Returns the id of its row, and `false` when the row waits already.
pub async fn queue_sync(
    c: &impl GenericClient,
    relay: RelayId,
    window: Window,
) -> Result<(i64, bool), Error> {
    let at = "queue a window of a relay";
    let name = format!("{SYNC}{}:{}-{}", relay.0, window.t_from, window.t_to);
    let args = serde_json::json!({ "relay": relay.0, "from": window.t_from, "to": window.t_to });
    // The update changes nothing: with it the statement returns the row that waits, also one of a command beside it.
    let row = c
        .query_one(
            "INSERT INTO job (name, args, state) VALUES ($1, $2::text::jsonb, 'queued') \
             ON CONFLICT (name) WHERE state = 'queued' DO UPDATE SET args = job.args RETURNING id, xmax = 0",
            &[&name, &args.to_string()],
        )
        .await
        .map_err(pg_error(at))?;
    Ok((get(&row, 0, at)?, get(&row, 1, at)?))
}

/// The windows whose row waits or runs, the oldest row first.
pub async fn syncs(store: &Store) -> Result<Vec<SyncRow>, Error> {
    let at = "read the windows that wait";
    let sql = "SELECT id, (args ->> 'relay')::bigint, (args ->> 'from')::bigint, (args ->> 'to')::bigint, \
                 state = 'running' \
               FROM job WHERE starts_with(name, $1) AND state IN ('queued', 'running') ORDER BY id";
    let read = async |pg: &tokio_postgres::Client| {
        let rows = pg.query(sql, &[&SYNC]).await.map_err(pg_error(at))?;
        let syncs = rows.iter().map(|r| {
            let of: [i64; 3] = [get(r, 1, at)?, get(r, 2, at)?, get(r, 3, at)?];
            let [relay, t_from, t_to] = of.map(|n| u64::try_from(n).unwrap_or(0));
            Ok(SyncRow {
                id: get(r, 0, at)?,
                relay: RelayId(u32::try_from(relay).unwrap_or(0)),
                window: Window { t_from, t_to },
                running: get(r, 4, at)?,
            })
        });
        syncs.collect()
    };
    store.postgres_run(Again::Always, read).await
}

/// `run` on the connection of the store: collect asks the window of the row `id` from `at` on.
pub async fn sync_runs(store: &Store, id: i64, at: SystemTime) -> Result<(), Error> {
    let write = async |pg: &tokio_postgres::Client| run(pg, id, at).await;
    store.postgres_run(Again::Always, write).await
}

/// The window of the row `id`, which waits or runs, ended at `at`: `done`, or `failed` with the status of its last
/// session in the checkpoint, when it had one.
pub async fn sync_ends(
    store: &Store,
    id: i64,
    (done, last): (bool, Option<Status>),
    at: SystemTime,
) -> Result<(), Error> {
    let state = if done { State::Done } else { State::Failed };
    let last = last.filter(|_| !done).map(Status::as_str);
    let write = async |pg: &tokio_postgres::Client| {
        pg.execute(
            "UPDATE job SET state = $2, started = coalesce(started, $3), ended = $3, \
               checkpoint = CASE WHEN $4::text IS NOT NULL THEN jsonb_build_object('status', $4::text) END \
             WHERE id = $1 AND state IN ('queued', 'running')",
            &[&id, &state.as_str(), &at, &last],
        )
        .await
        .map_err(pg_error("end a window of a relay"))
    };
    store.postgres_run(Again::Always, write).await.map(|_| ())
}

/// Queues a row of `name` with `args` when its newest row is `failed` or it has none: a job that runs once, and again
/// after a failure only, from the checkpoint of the failed row. Returns whether it wrote the row.
pub async fn queue_once(
    c: &impl GenericClient,
    name: &str,
    args: &serde_json::Value,
) -> Result<bool, Error> {
    let written = c
        .execute(
            "INSERT INTO job (name, args, state, checkpoint) SELECT $1, $2::text::jsonb, 'queued', last.checkpoint \
             FROM (SELECT 1) AS one LEFT JOIN \
               (SELECT state, checkpoint FROM job WHERE name = $1 ORDER BY id DESC LIMIT 1) AS last ON true \
             WHERE coalesce(last.state, 'failed') = 'failed' \
             ON CONFLICT (name) WHERE state = 'queued' DO NOTHING",
            &[&name, &args.to_string()],
        )
        .await
        .map_err(pg_error(format!("queue the job {name}")))?;
    Ok(written == 1)
}

/// The state of the newest row of each name of `names`; a name with no row is not in the answer.
pub async fn states(
    c: &impl GenericClient,
    names: &[String],
) -> Result<Vec<(String, State)>, Error> {
    let at = "read the states of the jobs";
    c.query(
        "SELECT DISTINCT ON (name) name, state FROM job WHERE name = ANY($1) ORDER BY name, id DESC",
        &[&names],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
    .collect()
}

/// The `args` of the `queued` row of the job `name`, such as the announcement of `keep`; `None` with no such row and
/// with one that has none.
pub async fn queued_args(
    c: &impl GenericClient,
    name: &str,
) -> Result<Option<serde_json::Value>, Error> {
    let at = "read the queued row of a job";
    let row = c
        .query_opt(
            "SELECT args FROM job WHERE name = $1 AND state = 'queued'",
            &[&name],
        )
        .await
        .map_err(pg_error(at))?;
    row.map_or(Ok(None), |row| json(&row, 0, at))
}

/// `queued_args` on the connection of the store: collect reads the announcement of `keep` for the bottom of history.
pub async fn stored_args(store: &Store, name: &str) -> Result<Option<serde_json::Value>, Error> {
    let read = async |pg: &tokio_postgres::Client| queued_args(pg, name).await;
    store.postgres_run(Again::Always, read).await
}

/// One row of `standing`.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub id: i64,
    pub name: String,
    pub state: State,
    pub started: Option<SystemTime>,
    pub ended: Option<SystemTime>,
    pub checkpoint: Option<serde_json::Value>,
}

/// The jobs whose name starts with `prefix`, which holds no `%` and no `_`: those that wait or run, in the order in which
/// they were queued, then the last one that is `done`.
pub async fn standing(store: &Store, prefix: &str) -> Result<Vec<Standing>, Error> {
    let at = "read where jobs stand";
    let sql = "SELECT id, name, state, started, ended, checkpoint \
               FROM (SELECT *, row_number() OVER (PARTITION BY state = 'done' ORDER BY id DESC) AS newest \
                     FROM job WHERE name LIKE $1 AND state IN ('queued', 'running', 'done')) j \
               WHERE state <> 'done' OR newest = 1 ORDER BY state = 'done', id";
    let like = format!("{prefix}%");
    let read = async |pg: &tokio_postgres::Client| {
        let rows = pg.query(sql, &[&like]).await.map_err(pg_error(at))?;
        let standing = rows.iter().map(|r| {
            Ok(Standing {
                id: get(r, 0, at)?,
                name: get(r, 1, at)?,
                state: get(r, 2, at)?,
                started: get(r, 3, at)?,
                ended: get(r, 4, at)?,
                checkpoint: json(r, 5, at)?,
            })
        });
        standing.collect()
    };
    store.postgres_run(Again::Always, read).await
}

/// The import runs with a `running` row, in the order of their ids: each writes now, waits, or its process went before
/// its end. A name `import:` with no run id is an error, never a row that is left out.
pub async fn running_imports(c: &impl GenericClient) -> Result<Vec<NonZeroU16>, Error> {
    let at = "read the running imports";
    let mut runs = Vec::new();
    for row in c
        .query(
            "SELECT DISTINCT name FROM job WHERE name LIKE 'import:%' AND state = 'running'",
            &[],
        )
        .await
        .map_err(pg_error(at))?
    {
        if let BodyWriter::Import(run) = get(&row, 0, at)? {
            runs.push(run);
        }
    }
    runs.sort_unstable();
    Ok(runs)
}

/// A run that did not end and can count on an event with no sighting of its own yet: a folder brings every event before
/// the first sighting, and a block of a file of events holds both (docs/spec/data.md#import).
const COUNTS_ON_EVENTS: &str = "name LIKE 'import:%' AND state = 'running' \
     AND NOT starts_with(coalesce(checkpoint -> 'source' ->> 'name', ''), 'jsonl:')";

/// The imports of a folder that did not end, in the order of their ids, each running now or stopped.
pub async fn open_folders(c: &impl GenericClient) -> Result<Vec<NonZeroU16>, Error> {
    let at = "read the imports of a folder that did not end";
    let mut runs = Vec::new();
    for row in c
        .query(
            &format!("SELECT name FROM job WHERE {COUNTS_ON_EVENTS}"),
            &[],
        )
        .await
        .map_err(pg_error(at))?
    {
        if let BodyWriter::Import(run) = get(&row, 0, at)? {
            runs.push(run);
        }
    }
    runs.sort_unstable();
    Ok(runs)
}

/// Sets the runs of `open_folders` `failed`: each reads its source from the start when it goes on (`Store::import`), so an
/// event that is removed now comes back with it.
pub async fn start_over(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        &format!("UPDATE job SET state = 'failed', ended = now() WHERE {COUNTS_ON_EVENTS}"),
        &[],
    )
    .await
    .map_err(pg_error("set the open imports back to their start"))?;
    Ok(())
}

/// What the job row of an import run says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRow {
    /// `running` also when the process of the run went before its end; `failed` when it reads its source again
    /// (`start_over`).
    pub state: State,
    /// `imports.source`; `None` for a run that wrote no checkpoint yet.
    pub source: Option<String>,
    pub started: Option<SystemTime>,
}

/// The job row of the import run `run`; `None` for a number that no run has, and for a run that `prune --import`
/// removed.
pub async fn import(c: &impl GenericClient, run: NonZeroU16) -> Result<Option<ImportRow>, Error> {
    let at = "read the job row of an import";
    let row = c
        .query_opt(
            "SELECT state, checkpoint -> 'source' ->> 'name', started FROM job WHERE name = $1 ORDER BY id DESC LIMIT 1",
            &[&BodyWriter::Import(run).to_string()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        Ok(ImportRow {
            state: get(&r, 0, at)?,
            source: get(&r, 1, at)?,
            started: get(&r, 2, at)?,
        })
    })
    .transpose()
}

/// The import run whose reading of its source started last, from its job row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastImport {
    pub run: u16,
    pub source: String,
    pub started_ms: i64,
    /// `None` for a run that is not `done`.
    pub ended: Option<SystemTime>,
    /// The new events that it has stored.
    pub events: u64,
    /// The `ok` of its report.
    pub ok: Option<bool>,
}

/// `None` before the first import. A row that this build cannot read is none.
pub async fn last_import(c: &impl GenericClient) -> Result<Option<LastImport>, Error> {
    let at = "read the last import";
    let row = c
        .query_opt(
            "SELECT substring(name FROM '^import:([0-9]+)$')::integer, checkpoint -> 'source' ->> 'name', \
               (checkpoint ->> 'started_ms')::bigint AS started_ms, CASE WHEN state = 'done' THEN ended END, \
               (checkpoint -> 'events' ->> 'new')::bigint, \
               CASE WHEN state = 'done' THEN (checkpoint -> 'report' ->> 'ok')::boolean END \
             FROM job WHERE name ~ '^import:[0-9]+$' AND checkpoint ? 'started_ms' \
             ORDER BY started_ms DESC, id DESC LIMIT 1",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        let run: i32 = get(&r, 0, at)?;
        let (source, started_ms): (Option<String>, i64) = (get(&r, 1, at)?, get(&r, 2, at)?);
        let events: Option<i64> = get(&r, 4, at)?;
        Ok(LastImport {
            run: u16::try_from(run).unwrap_or(0),
            source: source.unwrap_or_default(),
            started_ms,
            ended: get(&r, 3, at)?,
            events: u64::try_from(events.unwrap_or(0)).unwrap_or(0),
            ok: get(&r, 5, at)?,
        })
    })
    .transpose()
}

/// Deletes the job row of the import run `run`, by which `import` finds the run of a source again: the next import of
/// the same source is then a new run (docs/spec/data.md#prune). The new events that it counted go into the row `recount`
/// of the prune `id`, and `uncount` takes those off that went. A second call for the same prune changes nothing.
pub async fn forget_import(c: &impl GenericClient, id: u64, run: NonZeroU16) -> Result<(), Error> {
    c.execute(
        "WITH gone AS (DELETE FROM job WHERE name = $1 RETURNING checkpoint), \
           counted AS (SELECT coalesce(sum(coalesce((checkpoint -> 'events' ->> 'new')::bigint, 0) \
             + coalesce((checkpoint ->> 'new_before')::bigint, 0)), 0)::bigint AS n \
             FROM gone WHERE checkpoint ? 'started_ms') \
         INSERT INTO job (name, args, state, started, ended) \
         SELECT $2, jsonb_build_object('events', n, 'prune', $3::text), 'done', now(), now() FROM counted \
         WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $2 AND args ->> 'prune' = $3::text)",
        &[
            &BodyWriter::Import(run).to_string(),
            &RECOUNT,
            &id.to_string(),
        ],
    )
    .await
    .map_err(pg_error("delete the job row of an import"))?;
    Ok(())
}

/// A delete of `n` events of the partition `p` by the prune of an import, with `absent` of its keys not here before it and
/// no part of a data version above `top`.
pub struct Going {
    pub p: u32,
    pub n: u64,
    pub absent: u64,
    pub top: u64,
}

/// Before the delete `going`: when the prune `id` stops in it, the next start knows by these numbers whether it ran.
pub async fn goes(c: &impl GenericClient, id: u64, going: Going) -> Result<(), Error> {
    let of = [u64::from(going.p), going.n, going.absent, going.top];
    let of = of.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    c.execute(
        "UPDATE job SET args = args || jsonb_build_object('going', to_jsonb($3::bigint[])) \
         WHERE name = $1 AND args ->> 'prune' = $2",
        &[&RECOUNT, &id.to_string(), &of.as_slice()],
    )
    .await
    .map_err(pg_error("name the events that go with an import"))?;
    Ok(())
}

/// The delete in which the prune `id` stopped: no `uncount` came after its `goes`.
pub async fn going(c: &impl GenericClient, id: u64) -> Result<Option<Going>, Error> {
    let at = "read the events that go with an import";
    let row = c
        .query_opt(
            "SELECT (args -> 'going' ->> 0)::bigint, (args -> 'going' ->> 1)::bigint, (args -> 'going' ->> 2)::bigint, \
               (args -> 'going' ->> 3)::bigint FROM job WHERE name = $1 AND args ->> 'prune' = $2 AND args ? 'going'",
            &[&RECOUNT, &id.to_string()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        let of: [i64; 4] = [
            get(&r, 0, at)?,
            get(&r, 1, at)?,
            get(&r, 2, at)?,
            get(&r, 3, at)?,
        ];
        let [p, n, absent, top] = of.map(|n| u64::try_from(n).unwrap_or(0));
        let p = u32::try_from(p).unwrap_or(0);
        Ok(Going { p, n, absent, top })
    })
    .transpose()
}

/// `n` events went with the import that the prune `id` undoes: the delete of `goes` has ended.
pub async fn uncount(c: &impl GenericClient, id: u64, n: u64) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET args = (args - 'going') || jsonb_build_object('events', (args ->> 'events')::bigint - $3) \
         WHERE name = $1 AND args ->> 'prune' = $2",
        &[
            &RECOUNT,
            &id.to_string(),
            &i64::try_from(n).unwrap_or(i64::MAX),
        ],
    )
    .await
    .map_err(pg_error("lower the number of the stored events"))?;
    Ok(())
}

/// The end of `forget_import`: when the events that went are those that the import had counted, no row stays.
pub async fn no_difference(c: &impl GenericClient, id: u64) -> Result<(), Error> {
    c.execute(
        "DELETE FROM job WHERE name = $1 AND args ->> 'prune' = $2 AND (args ->> 'events')::bigint = 0",
        &[&RECOUNT, &id.to_string()],
    )
    .await
    .map_err(pg_error("delete the recount row of a prune"))?;
    Ok(())
}

/// The newest row of one name.
#[derive(Clone, Debug, PartialEq)]
pub struct Newest {
    pub id: i64,
    pub name: String,
    pub state: State,
    pub checkpoint: Option<serde_json::Value>,
}

/// The newest row of each name of `names`; a name with no row is not in the answer.
pub async fn newest(c: &impl GenericClient, names: &[String]) -> Result<Vec<Newest>, Error> {
    let at = "read the newest rows of the jobs";
    c.query(
        "SELECT DISTINCT ON (name) id, name, state, checkpoint FROM job WHERE name = ANY($1) ORDER BY name, id DESC",
        &[&names],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Newest {
            id: get(r, 0, at)?,
            name: get(r, 1, at)?,
            state: get(r, 2, at)?,
            checkpoint: json(r, 3, at)?,
        })
    })
    .collect()
}

/// The row `id` runs: `running`, since `at` when it did not run before.
pub async fn run(c: &impl GenericClient, id: i64, at: SystemTime) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET state = 'running', started = coalesce(started, $2) WHERE id = $1",
        &[&id, &at],
    )
    .await
    .map_err(pg_error("start a queued job"))?;
    Ok(())
}

/// Writes `checkpoint` into the row `id`.
pub async fn save(
    c: &impl GenericClient,
    id: i64,
    checkpoint: &serde_json::Value,
) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET checkpoint = $2::text::jsonb WHERE id = $1",
        &[&id, &checkpoint.to_string()],
    )
    .await
    .map_err(pg_error("write the checkpoint of a job"))?;
    Ok(())
}

/// Writes a new row of `name` in state `running` since `at` and returns its id.
pub async fn start(
    c: &impl GenericClient,
    name: &str,
    args: &serde_json::Value,
    at: SystemTime,
) -> Result<i64, Error> {
    let step = format!("start the job {name}");
    let row = c
        .query_one(
            "INSERT INTO job (name, args, state, started) VALUES ($1, $2::text::jsonb, 'running', $3) RETURNING id",
            &[&name, &args.to_string(), &at],
        )
        .await
        .map_err(pg_error(step.clone()))?;
    get(&row, 0, &step)
}

/// `args.id` of the row `id` becomes `backup`: the backup that its run makes.
pub async fn backup_of(c: &impl GenericClient, id: i64, backup: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET args = jsonb_set(args, '{id}', to_jsonb($2::text)) WHERE id = $1",
        &[&id, &backup],
    )
    .await
    .map_err(pg_error("name the backup of a job row"))?;
    Ok(())
}

/// The row `id` of a `backup run` that goes on: it moved at `at` (`BackupFacts::moved_ms`). Its end writes another
/// checkpoint.
pub async fn backup_moved(c: &impl GenericClient, id: i64, at: SystemTime) -> Result<(), Error> {
    save(c, id, &serde_json::json!({ "moved_ms": unix_ms(at) })).await
}

/// The rows of `name` that a run starting at `at` answers: each `queued` one, and each `running` one, whose process is
/// dead when the caller holds the job lock of `name`. They become `running`; with none, a new row. A row queued later
/// stays queued. One statement; returns the ids, for `end`.
pub async fn take(c: &impl GenericClient, name: &str, at: SystemTime) -> Result<Vec<i64>, Error> {
    let step = format!("start the job {name}");
    c.query(
        "WITH up AS (UPDATE job SET state = 'running', started = $2 \
           WHERE name = $1 AND state IN ('queued', 'running') RETURNING id), \
         new AS (INSERT INTO job (name, state, started) SELECT $1, 'running', $2 \
           WHERE NOT EXISTS (SELECT 1 FROM up) RETURNING id) \
         SELECT id FROM up UNION ALL SELECT id FROM new",
        &[&name, &at],
    )
    .await
    .map_err(pg_error(step.clone()))?
    .iter()
    .map(|r| get(r, 0, &step))
    .collect()
}

/// Those of the rows `ids` that still run ended at `at`: `done`, or `failed`.
pub async fn end(
    c: &impl GenericClient,
    ids: &[i64],
    done: bool,
    at: SystemTime,
) -> Result<(), Error> {
    let state = if done { State::Done } else { State::Failed };
    c.execute(
        "UPDATE job SET state = $2, ended = $3 WHERE id = ANY($1) AND state = 'running'",
        &[&ids, &state.as_str(), &at],
    )
    .await
    .map_err(pg_error("end the job rows"))?;
    Ok(())
}

/// Each `running` row of `name` becomes `failed` at `at`: the caller holds the job lock, so their process is dead.
pub async fn fail_running(c: &impl GenericClient, name: &str, at: SystemTime) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET state = 'failed', ended = $2 WHERE name = $1 AND state = 'running'",
        &[&name, &at],
    )
    .await
    .map_err(pg_error(format!(
        "end the rows of a dead process of the job {name}"
    )))?;
    Ok(())
}

/// The newest `running` row of a job, for the message of a command that finds its lock taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// `args.by`, the command, and `args.id`, the backup that it works on.
    pub by: Option<String>,
    /// `args.daily`: maintain runs the command.
    pub daily: bool,
    pub id: Option<String>,
    /// `HH:MM` UTC.
    pub started: Option<String>,
    /// Whole minutes from the start to the time of the call.
    pub minutes: Option<i64>,
}

/// The holder of the job `name` at `at`; `None` with no `running` row.
pub async fn holder(
    c: &impl GenericClient,
    name: &str,
    at: SystemTime,
) -> Result<Option<Holder>, Error> {
    let step = format!("read the holder of the job {name}");
    let row = c
        .query_opt(
            "SELECT args ->> 'by', coalesce((args ->> 'daily')::boolean, false), args ->> 'id', to_char(started AT TIME ZONE 'UTC', 'HH24:MI'), \
               floor(extract(epoch FROM $2::timestamptz - started) / 60)::bigint \
             FROM job WHERE name = $1 AND state = 'running' ORDER BY id DESC LIMIT 1",
            &[&name, &at],
        )
        .await
        .map_err(pg_error(step.clone()))?;
    row.map(|r| {
        Ok(Holder {
            by: get(&r, 0, &step)?,
            daily: get(&r, 1, &step)?,
            id: get(&r, 2, &step)?,
            started: get(&r, 3, &step)?,
            minutes: get(&r, 4, &step)?,
        })
    })
    .transpose()
}

/// The checkpoint of the newest row of `name`: the position of a job that keeps one row. `None` with no row or no
/// checkpoint.
pub async fn position(
    c: &impl GenericClient,
    name: &str,
) -> Result<Option<serde_json::Value>, Error> {
    let at = format!("read the checkpoint of the job {name}");
    let row = c
        .query_opt(
            "SELECT checkpoint FROM job WHERE name = $1 ORDER BY id DESC LIMIT 1",
            &[&name],
        )
        .await
        .map_err(pg_error(at.clone()))?;
    row.map_or(Ok(None), |r| json(&r, 0, &at))
}

/// The checkpoint of the newest row of `name` that runs, or that ran when its process ended; `None` as for `position`.
pub async fn running_position(
    c: &impl GenericClient,
    name: &str,
) -> Result<Option<serde_json::Value>, Error> {
    let at = format!("read the checkpoint of the running job {name}");
    let row = c
        .query_opt(
            "SELECT checkpoint FROM job WHERE name = $1 AND state = 'running' ORDER BY id DESC LIMIT 1",
            &[&name],
        )
        .await
        .map_err(pg_error(at.clone()))?;
    row.map_or(Ok(None), |r| json(&r, 0, &at))
}

/// Writes `checkpoint` into the newest row of `name`, `done` at `at`, or into a first one.
pub async fn set_position(
    c: &impl GenericClient,
    name: &str,
    checkpoint: &serde_json::Value,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "WITH up AS (UPDATE job SET state = 'done', started = $3, ended = $3, checkpoint = $2::text::jsonb \
           WHERE id = (SELECT max(id) FROM job WHERE name = $1) RETURNING id) \
         INSERT INTO job (name, state, started, ended, checkpoint) \
         SELECT $1, 'done', $3, $3, $2::text::jsonb WHERE NOT EXISTS (SELECT 1 FROM up)",
        &[&name, &checkpoint.to_string(), &at],
    )
    .await
    .map_err(pg_error(format!("write the checkpoint of the job {name}")))?;
    Ok(())
}

/// Writes a row of `name` that is `done` at `at`: the mark of a step that ended.
pub async fn done(
    c: &impl GenericClient,
    name: &str,
    args: &serde_json::Value,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO job (name, args, state, started, ended) VALUES ($1, $2::text::jsonb, 'done', $3, $3)",
        &[&name, &args.to_string(), &at],
    )
    .await
    .map_err(pg_error(format!("write the end of the job {name}")))?;
    Ok(())
}

/// The end of the newest `done` row of `name`, and its `args.id`; `None` with none.
pub async fn last_done(
    c: &impl GenericClient,
    name: &str,
) -> Result<Option<(SystemTime, Option<String>)>, Error> {
    let at = format!("read the last end of the job {name}");
    let row = c
        .query_opt(
            "SELECT ended, args ->> 'id' FROM job WHERE name = $1 AND state = 'done' AND ended IS NOT NULL \
             ORDER BY ended DESC, id DESC LIMIT 1",
            &[&name],
        )
        .await
        .map_err(pg_error(at.clone()))?;
    row.map(|r| Ok((get(&r, 0, &at)?, get(&r, 1, &at)?)))
        .transpose()
}

/// What the proofs say of the newest complete backup (docs/spec/deploy.md#backup-verify): the number of the verify
/// cycle, the partitions that it proved, and those that the backup names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cycle {
    pub cycle: u32,
    pub done: u64,
    pub total: u64,
    /// Its partitions with no passed proof.
    pub unproven: u64,
    /// Since when, Unix ms, each of its partitions and PostgreSQL files has a passed proof: the start of the oldest of
    /// the backups that proved them last. A partition with none counts from the oldest backup that names it, or from
    /// its failed proof.
    pub oldest_ms: i64,
    /// How many of the partitions were late then (`verify::late`).
    pub late: u64,
}

impl Cycle {
    /// The start of the last proven backup, Unix ms: every partition and file of the newest one was proven on it or on
    /// a later one. `None` while a partition has no passed proof.
    pub fn proven_ms(&self) -> Option<i64> {
        (self.unproven == 0).then_some(self.oldest_ms)
    }
}

// docs/spec/cli.md#status, "Parts".
/// What the target holds and has room for, as a backup run left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct TargetRoom {
    /// The bytes of every file at the target.
    pub used_bytes: u64,
    /// Null for a target that gives no such figure: an object store.
    pub free_bytes: Option<u64>,
    /// About the bytes in 30 days, when each day writes as much as the days since the oldest backup; null before the
    /// backups span a day.
    pub in_30_days_bytes: Option<u64>,
    /// The days that a backup is kept, `[resources] backups` of the run; null when it did not read the configuration, and
    /// then it removed no backup for its age.
    pub kept_days: Option<u32>,
}

/// How a `backup run` or a `backup verify` ended, for its row.
#[derive(Clone, Debug, Default)]
pub struct BackupEnd<'a> {
    /// The verify cycle after the run; `None` when the run knows no newest backup.
    pub cycle: Option<Cycle>,
    /// What a verify waits for with proofs left.
    pub waits: Option<&'a str>,
    pub room: Option<TargetRoom>,
    /// `None`: the run is `done`.
    pub error: Option<BackupError<'a>>,
}

/// Why a run is not `done`.
#[derive(Clone, Copy, Debug)]
pub struct BackupError<'a> {
    pub text: &'a str,
    /// The ways on, for a person.
    pub fix: &'a [String],
    /// A check ended the run before its first write: it is `refused`, not `failed`.
    pub refused: bool,
}

impl BackupEnd<'_> {
    fn state(&self) -> State {
        match self.error {
            None => State::Done,
            Some(BackupError { refused: true, .. }) => State::Refused,
            Some(_) => State::Failed,
        }
    }

    /// The checkpoint of the row. A text of PostgreSQL holds no NUL, and an engine error can hold a whole statement.
    fn checkpoint(&self) -> String {
        let text =
            |t: &str| -> String { t.chars().filter(|c| *c != '\0').take(ERROR_CHARS).collect() };
        serde_json::json!({
            "cycle": self.cycle,
            "waits": self.waits,
            "room": self.room,
            "error": self.error.map(|e| text(e.text)),
            "fix": self.error.map(|e| e.fix.iter().map(|f| text(f)).collect::<Vec<_>>()),
        })
        .to_string()
    }
}

/// The row `id` of a `backup run` or a `backup verify` ended at `at` as `end` says.
pub async fn end_backup(
    c: &impl GenericClient,
    id: i64,
    at: SystemTime,
    end: &BackupEnd<'_>,
) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET state = $2, ended = $3, checkpoint = $4::text::jsonb WHERE id = $1",
        &[&id, &end.state().as_str(), &at, &end.checkpoint()],
    )
    .await
    .map_err(pg_error("end the job row of a backup"))?;
    Ok(())
}

/// After a restore, which makes each statistics table again: a run that failed before it is over
/// (docs/spec/statistics.md#failed).
pub(crate) async fn without_failures(c: &impl GenericClient) -> Result<(), Error> {
    c.execute("DELETE FROM job WHERE starts_with(name, $1)", &[&FAILED])
        .await
        .map_err(pg_error("end the failures of the statistics of a restore"))?;
    Ok(())
}

/// The SQL condition of a row that engines with no record hold too, so a restore takes them as empty: the `done` row of
/// a rewrite, which `migrate` writes on tables with no part (`migrations::rewrite`), and a refused run, which wrote
/// nothing. Never NULL.
pub(crate) const OF_NO_RECORD: &str =
    "(state = 'done' AND starts_with(name, 'migrate:') OR state = 'refused')";

/// The command `by` refused at `at` before it took the job lock, for `error` with the ways on `fix`: a row that names no
/// backup.
pub async fn backup_refused(
    c: &impl GenericClient,
    by: &str,
    at: SystemTime,
    error: &str,
    fix: &[String],
) -> Result<(), Error> {
    let end = BackupEnd {
        error: Some(BackupError {
            text: error,
            fix,
            refused: true,
        }),
        ..BackupEnd::default()
    };
    c.execute(
        "INSERT INTO job (name, args, state, started, ended, checkpoint) \
         VALUES ($1, jsonb_build_object('by', $2::text), $3, $4, $4, $5::text::jsonb)",
        &[&BACKUP, &by, &end.state().as_str(), &at, &end.checkpoint()],
    )
    .await
    .map_err(pg_error("write the refusal of a backup"))?;
    Ok(())
}

/// Forgets when the daily backup of maintain ran last, so the next one is due at once. After a restore that time is of the
/// old installation, and only the first backup of the new one shows whether the target is its own.
pub(crate) async fn backup_is_due(c: &impl GenericClient) -> Result<(), Error> {
    c.execute("DELETE FROM job WHERE name = 'maintain:backup'", &[])
        .await
        .map_err(pg_error("forget the daily backup of the old installation"))?;
    Ok(())
}

/// Whether the shipped list of `release` was seeded.
pub async fn seeded(c: &impl GenericClient, release: &str) -> Result<bool, Error> {
    let at = "read the seed job";
    let row = c
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM job WHERE name = $1 AND args ->> 'release' = $2)",
            &[&SEED, &release],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// The mark of a seed of `release` that ended at `at`, written in the transaction of the last URLs.
pub async fn seed_done(c: &impl GenericClient, release: &str, at: SystemTime) -> Result<(), Error> {
    done(c, SEED, &serde_json::json!({ "release": release }), at).await
}

/// What `BackupLate` and `BackupVerifyFailed` read (docs/spec/flow.md#alerts), from one committed state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupFacts {
    /// The end of the newest backup run that is `done`, of those that ended by the time of the read: a later one comes
    /// from a clock that was ahead. `None` before the first.
    pub done_at: Option<SystemTime>,
    /// When maintain first saw a backup target with no backup yet (`Coordination::backup_target_seen`).
    pub target_at: Option<SystemTime>,
    /// When the `backup run` that has no end yet began, Unix ms. The row of a dead process stays until the next run.
    pub began_ms: Option<i64>,
    /// When that run moved last, Unix ms: its start, then each `backup_moved`.
    pub moved_ms: Option<i64>,
    /// The partitions and PostgreSQL files that a failed verify marked bad, until the next backup.
    pub bad_chains: u64,
    /// The partitions of the record that a verify found damaged on the data disk of this host.
    pub record_bad: u64,
    /// What the proofs say of the newest backup, as the last run that knew it left it; `None` before one.
    pub cycle: Option<Cycle>,
}

/// Writes the `queued` row of `Coordination::backup_target_seen`.
pub async fn backup_target_seen(c: &impl GenericClient, at: SystemTime) -> Result<bool, Error> {
    let written = c
        .execute(
            "INSERT INTO job (name, state, started) SELECT $1, 'queued', $3 \
             WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $1 \
               AND ((state = 'queued' AND started <= $3) \
                 OR (state = 'done' AND args ->> 'by' = $2 AND ended <= $3))) \
             ON CONFLICT (name) WHERE state = 'queued' DO UPDATE SET started = excluded.started \
               WHERE job.started > excluded.started",
            &[&BACKUP, &BACKUP_RUN, &at],
        )
        .await
        .map_err(pg_error("write the first sight of a backup target"))?;
    Ok(written == 1)
}

/// The facts of `Coordination::backup_facts`, in one statement.
pub async fn backup_facts(c: &impl GenericClient, now: SystemTime) -> Result<BackupFacts, Error> {
    let at = "read the backup facts";
    let row = c
        .query_one(
            "SELECT max(ended) FILTER (WHERE state = 'done' AND args ->> 'by' = $2 AND ended <= $3), \
                    max(started) FILTER (WHERE state = 'queued'), \
                    (SELECT count(*) FROM backup_proof WHERE chain_bad), \
                    (SELECT checkpoint -> 'cycle' FROM job WHERE name = $1 \
                       AND jsonb_typeof(checkpoint -> 'cycle') = 'object' ORDER BY id DESC LIMIT 1), \
                    (SELECT count(*) FROM backup_proof WHERE record_bad), \
                    max(coalesce((checkpoint ->> 'moved_ms')::bigint, floor(extract(epoch FROM started) * 1000)::bigint)) \
                      FILTER (WHERE state = 'running' AND args ->> 'by' = $2), \
                    max(floor(extract(epoch FROM started) * 1000)::bigint) \
                      FILTER (WHERE state = 'running' AND args ->> 'by' = $2) \
             FROM job WHERE name = $1",
            &[&BACKUP, &BACKUP_RUN, &now],
        )
        .await
        .map_err(pg_error(at))?;
    // A count is never below 0.
    let count = |i| get::<i64>(&row, i, at).map(|n| u64::try_from(n).unwrap_or(0));
    Ok(BackupFacts {
        done_at: get(&row, 0, at)?,
        target_at: get(&row, 1, at)?,
        began_ms: get(&row, 6, at)?,
        moved_ms: get(&row, 5, at)?,
        bad_chains: count(2)?,
        record_bad: count(4)?,
        cycle: json(&row, 3, at)?.and_then(|v| serde_json::from_value(v).ok()),
    })
}

/// The start and the end of a job, in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Raise {
    pub started: i64,
    pub ended: i64,
}

/// How far the raises and the imports have come, by the newest `done` row of each job.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Raises {
    /// The refetch of a kind, where it left no event of the kind at `meta` (docs/spec/collect.md#refetch).
    pub served: BTreeMap<u16, Raise>,
    /// The end of an import run, in Unix milliseconds; one that runs or has stopped is not here.
    pub ended: BTreeMap<u16, i64>,
    /// The last rebuild that ended of each table of `RAISED`.
    pub rebuilt: BTreeMap<String, Raise>,
    /// Those of them of which a rebuild waits or runs, or the last one failed.
    pub open: BTreeSet<String>,
}

/// The tables that keep numbers over the tags of events, which a raise brings only into their next rebuild
/// (docs/spec/statistics.md#level-raise).
const RAISED: [&str; 4] = ["deletion", "author_counts", "list_span", "cited_day"];

/// Whether a refetch of one of `kinds`, whose tags `table` reads, has ended since the last rebuild of that table began:
/// the table can lack tags that it brought (docs/spec/statistics.md#level-raise, rule 5).
pub async fn lacks_refetched(
    c: &impl GenericClient,
    table: &str,
    kinds: &[u16],
) -> Result<bool, Error> {
    let at = "read the refetches that a table lacks";
    let refetches: Vec<String> = kinds.iter().map(|kind| format!("refetch:{kind}")).collect();
    let row = c
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM job AS r WHERE name = ANY($2) AND state = 'done' \
               AND NOT EXISTS (SELECT 1 FROM job WHERE name = $1 AND state = 'done' AND started > r.ended))",
            &[&format!("rebuild:{table}"), &refetches],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// The newest insert day whose job began, and the headlines that had their turn on it, by name: their tables were done,
/// and each period with a value has its row in `headline_log` (docs/spec/statistics.md#headline-log).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Headlines {
    /// 0: no job of a day began.
    pub day: i32,
    pub written: BTreeSet<String>,
}

/// What the job rows say of the raises and of the import runs `imports`.
pub async fn raises(c: &impl GenericClient, imports: &[u16]) -> Result<Raises, Error> {
    let at = "read the ends of the raises and of the imports";
    let names: Vec<String> = (imports.iter())
        .map(|run| format!("import:{run}"))
        .chain(RAISED.map(|table| format!("rebuild:{table}")))
        .collect();
    let rows = c
        .query(
            "SELECT DISTINCT ON (name) name, started, ended, coalesce(NOT checkpoint -> 'end' -> 'left' ? 'meta', false) \
             FROM job WHERE (name = ANY($1) OR name LIKE 'refetch:%') AND state = 'done' \
               AND started IS NOT NULL AND ended IS NOT NULL \
             ORDER BY name, id DESC",
            &[&names],
        )
        .await
        .map_err(pg_error(at))?;
    let open = c
        .query(
            "SELECT name FROM (SELECT DISTINCT ON (name) name, state FROM job WHERE name = ANY($1) ORDER BY name, id DESC) AS j \
             WHERE name LIKE 'rebuild:%' AND state <> 'done'",
            &[&names],
        )
        .await
        .map_err(pg_error(at))?;
    let mut raises = Raises::default();
    for row in open {
        let name: String = get(&row, 0, at)?;
        raises
            .open
            .extend(name.strip_prefix("rebuild:").map(str::to_owned));
    }
    for row in rows {
        let name: String = get(&row, 0, at)?;
        let (started, ended): (SystemTime, SystemTime) = (get(&row, 1, at)?, get(&row, 2, at)?);
        let raise = Raise {
            started: unix_ms(started),
            ended: unix_ms(ended),
        };
        let is_served: bool = get(&row, 3, at)?;
        match name.split_once(':') {
            Some(("rebuild", table)) => {
                raises.rebuilt.insert(table.to_owned(), raise);
            }
            Some(("import", run)) => {
                raises
                    .ended
                    .extend(run.parse().ok().map(|run| (run, raise.ended)));
            }
            Some(("refetch", kind)) if is_served => {
                raises
                    .served
                    .extend(kind.parse().ok().map(|kind| (kind, raise)));
            }
            _ => {}
        }
    }
    Ok(raises)
}

/// How far the jobs of maintain are (docs/spec/flow.md#metrics), from one committed state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsDone {
    /// The lowest `done_ins` of the tables of the day job that hold a day; `None`: none of them does.
    pub day: Option<i32>,
    /// The end, Unix ms, of the first daily compaction that left a partition; `None`: the last one left none.
    pub waits_since: Option<i64>,
    /// The start of the newest backup run that is `done`, of those that ended by the time of the read, as for
    /// `BackupFacts::done_at`.
    pub backup: Option<SystemTime>,
    /// The derived tables that are not whole, statistics and read indexes, each since when, the oldest first.
    pub incomplete: Vec<(String, SystemTime)>,
    /// The oldest mark of an insert day whose rows a read index can lack.
    pub marked_since: Option<SystemTime>,
    /// Each of the asked jobs whose newest run has not ended, with its `STARTS`.
    pub starts: BTreeMap<String, i64>,
}

/// The key, in the checkpoint of a job of maintain that runs or that a kill ended, of how many times it began since a
/// run of it ended.
pub const STARTS: &str = "starts";

/// The facts of `Coordination::jobs_done`, in one statement.
async fn jobs_done(
    c: &impl GenericClient,
    tables: &[&str],
    jobs: &[&str],
    now: SystemTime,
) -> Result<JobsDone, Error> {
    let at = "read how far the jobs are";
    let row = c
        .query_one(
            "SELECT (SELECT min(done_ins) FROM derived WHERE tbl = ANY($1) AND done_ins > 0), \
                    (SELECT checkpoint -> $3 FROM job WHERE name = $2 ORDER BY id DESC LIMIT 1), \
                    (SELECT max(started) FROM job \
                     WHERE name = $4 AND state = 'done' AND args ->> 'by' = $5 AND ended <= $6), \
                    ARRAY(SELECT tbl FROM derived WHERE state <> 'ok' ORDER BY coalesce(since, updated), tbl), \
                    ARRAY(SELECT coalesce(since, updated) FROM derived WHERE state <> 'ok' \
                          ORDER BY coalesce(since, updated), tbl), \
                    (SELECT min(since) FROM marked_day), \
                    (SELECT jsonb_object_agg(name, checkpoint -> $8) FROM job \
                     WHERE name = ANY($7) AND checkpoint -> $8 IS NOT NULL)",
            &[
                &tables,
                &COMPACT,
                &WAITS_SINCE,
                &BACKUP,
                &BACKUP_RUN,
                &now,
                &jobs,
                &STARTS,
            ],
        )
        .await
        .map_err(pg_error(at))?;
    Ok(JobsDone {
        day: get(&row, 0, at)?,
        waits_since: json(&row, 1, at)?.and_then(|v| v.as_i64()),
        backup: get(&row, 2, at)?,
        incomplete: get::<Vec<String>>(&row, 3, at)?
            .into_iter()
            .zip(get::<Vec<SystemTime>>(&row, 4, at)?)
            .collect(),
        marked_since: get(&row, 5, at)?,
        starts: json(&row, 6, at)?
            .as_ref()
            .and_then(|all| all.as_object())
            .into_iter()
            .flatten()
            .filter_map(|(job, starts)| Some((job.clone(), starts.as_i64()?)))
            .collect(),
    })
}

/// One run of a command that holds the job lock `backup`, from its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupRun {
    /// `args.by`: `backup run` or `backup verify`.
    pub by: String,
    /// The backup that it worked on.
    pub id: Option<String>,
    pub started: SystemTime,
    /// `None`: it runs, or its process died and no later run has ended its row.
    pub ended: Option<SystemTime>,
    pub state: State,
    /// Why it failed; `None` with no text: its process died.
    pub error: Option<String>,
    /// What a verify waits for with proofs left: the partition with no room, or the governor.
    pub waits: Option<String>,
}

/// A command of the backups that a check ended before its first write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// `backup run` or `backup verify`.
    pub by: String,
    pub at: SystemTime,
    pub error: String,
    /// The ways on.
    pub fix: Vec<String>,
}

/// A partition or a PostgreSQL file whose last proof failed, until the next backup starts it again (`chain_bad`): its
/// new piece is not proven, and not damaged. One that is damaged in the record (`record_bad`) stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedProof {
    /// A ClickHouse table, or `pg:<table>`.
    pub tbl: String,
    pub partition: String,
    pub backup: String,
    pub at: SystemTime,
    pub detail: Option<String>,
}

/// What `status` shows of the backups (docs/spec/api.md#res-status), from one committed state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupStatus {
    /// The end of the newest `backup run` that is `done`, by the rule of `BackupFacts::done_at`, and its backup.
    pub last_ok: Option<(SystemTime, Option<String>)>,
    /// The row of each of the two commands that ended last, by the clock of the read, and that of a run with no end yet.
    /// A refused run is none of them: it did not start.
    pub runs: Vec<BackupRun>,
    /// The last command, when it was refused and no run of the same command ended after it.
    pub refused: Option<Refusal>,
    /// The room of the target after the last run that read it.
    pub room: Option<TargetRoom>,
    /// The verify cycle as the last run that knew the newest backup left it; `None` before one.
    pub cycle: Option<Cycle>,
    /// The time of the newest failed proof, and how many partitions and files have one.
    pub last_failure: Option<SystemTime>,
    pub failures: u64,
    /// The newest of them.
    pub failed: Vec<FailedProof>,
}

/// The object `key` of the checkpoint of the last command of the backups that wrote one.
async fn left_by_a_run<T: serde::de::DeserializeOwned>(
    c: &impl GenericClient,
    key: &str,
    at: &str,
) -> Result<Option<T>, Error> {
    let row = c
        .query_opt(
            "SELECT checkpoint -> $2 FROM job WHERE name = $1 \
               AND jsonb_typeof(checkpoint -> $2) = 'object' ORDER BY id DESC LIMIT 1",
            &[&BACKUP, &key],
        )
        .await
        .map_err(pg_error(at))?;
    let value = row.map_or(Ok(None), |r| json(&r, 0, at))?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// The rows of `Coordination::backup_status`, on a transaction whose statements read one committed state.
pub async fn backup_status(c: &impl GenericClient, now: SystemTime) -> Result<BackupStatus, Error> {
    let at = "read the backup status";
    let last_ok = c
        .query_opt(
            "SELECT ended, args ->> 'id' FROM job WHERE name = $1 AND state = 'done' AND args ->> 'by' = $2 \
               AND ended <= $3 ORDER BY ended DESC, id DESC LIMIT 1",
            &[&BACKUP, &BACKUP_RUN, &now],
        )
        .await
        .map_err(pg_error(at))?
        .map(|r| Ok::<_, Error>((get(&r, 0, at)?, get(&r, 1, at)?)))
        .transpose()?;
    let runs = c
        .query(
            "SELECT DISTINCT ON (args ->> 'by', ended IS NULL) args ->> 'by', args ->> 'id', started, ended, state, \
               checkpoint ->> 'error', checkpoint ->> 'waits' \
             FROM job WHERE name = $1 AND args ->> 'by' IS NOT NULL AND started IS NOT NULL AND state <> 'refused' \
             ORDER BY args ->> 'by', ended IS NULL, ended > $2, ended DESC, id DESC",
            &[&BACKUP, &now],
        )
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| {
            Ok(BackupRun {
                by: get(r, 0, at)?,
                id: get(r, 1, at)?,
                started: get(r, 2, at)?,
                ended: get(r, 3, at)?,
                state: get(r, 4, at)?,
                error: get(r, 5, at)?,
                waits: get(r, 6, at)?,
            })
        })
        .collect::<Result<_, Error>>()?;
    let refused = c
        .query_opt(
            "SELECT args ->> 'by', ended, coalesce(checkpoint ->> 'error', ''), \
               ARRAY(SELECT jsonb_array_elements_text(checkpoint -> 'fix')) \
             FROM job AS r WHERE name = $1 AND state = 'refused' AND args ->> 'by' IS NOT NULL AND ended <= $2 \
               AND jsonb_typeof(checkpoint -> 'fix') = 'array' \
               AND NOT EXISTS (SELECT 1 FROM job AS later WHERE later.name = $1 AND later.state IN ('done', 'failed') \
                 AND later.args ->> 'by' = r.args ->> 'by' AND later.ended > r.ended AND later.ended <= $2) \
             ORDER BY ended DESC, id DESC LIMIT 1",
            &[&BACKUP, &now],
        )
        .await
        .map_err(pg_error(at))?
        .map(|r| {
            Ok::<_, Error>(Refusal {
                by: get(&r, 0, at)?,
                at: get(&r, 1, at)?,
                error: get(&r, 2, at)?,
                fix: get(&r, 3, at)?,
            })
        })
        .transpose()?;
    let cycle = left_by_a_run(c, "cycle", at).await?;
    let room = left_by_a_run(c, "room", at).await?;
    let failed = c
        .query(
            "SELECT tbl, partition, backup, proven_at, detail, count(*) OVER () FROM backup_proof \
             WHERE result = 'fail' AND (chain_bad OR record_bad) ORDER BY proven_at DESC, tbl, partition LIMIT $1",
            &[&FAILED_SHOWN],
        )
        .await
        .map_err(pg_error(at))?;
    let failures = failed.first().map_or(Ok(0), |r| get::<i64>(r, 5, at))?;
    let failed = failed
        .iter()
        .map(|r| {
            Ok(FailedProof {
                tbl: get(r, 0, at)?,
                partition: get(r, 1, at)?,
                backup: get(r, 2, at)?,
                at: get(r, 3, at)?,
                detail: get(r, 4, at)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(BackupStatus {
        last_ok,
        runs,
        refused,
        room,
        cycle,
        last_failure: failed.first().map(|f| f.at),
        failures: u64::try_from(failures).unwrap_or(0),
        failed,
    })
}

impl Coordination {
    pub async fn last_import(&self) -> Result<Option<LastImport>, Error> {
        self.run(Again::Always, |c| async move {
            let last = last_import(&c).await;
            (c, last)
        })
        .await
    }

    /// How far the jobs of maintain are at `now`; `tables`: those of the day job of this build, and `jobs` those whose
    /// starts are asked. A row of another one does not count.
    pub async fn jobs_done(
        &self,
        tables: &[&str],
        jobs: &[&str],
        now: SystemTime,
    ) -> Result<JobsDone, Error> {
        self.run(Again::Always, |c| async move {
            let done = jobs_done(&c, tables, jobs, now).await;
            (c, done)
        })
        .await
    }

    /// The `args` of the `queued` row of the job `name` (`queued_args`): maintain reads the announcement of `keep` at
    /// each tick.
    pub async fn queued_args(&self, name: &str) -> Result<Option<serde_json::Value>, Error> {
        self.run(Again::Always, |c| async move {
            let args = queued_args(&c, name).await;
            (c, args)
        })
        .await
    }

    /// The positions of the jobs `<prefix><name>` that are not empty, each with its `name`: maintain reads the failed
    /// tables of the statistics at each tick.
    pub async fn positions(&self, prefix: &str) -> Result<Vec<(String, serde_json::Value)>, Error> {
        let at = "read the positions of jobs";
        let sql = "SELECT substr(name, length($1) + 1), checkpoint FROM job \
                   WHERE starts_with(name, $1) AND checkpoint IS NOT NULL AND checkpoint <> '{}' ORDER BY id";
        self.run(Again::Always, |c| async move {
            let read = async {
                let rows = c.query(sql, &[&prefix]).await.map_err(pg_error(at))?;
                let position = |row| Ok((get(row, 0, at)?, json(row, 1, at)?.unwrap_or_default()));
                rows.iter().map(position).collect()
            }
            .await;
            (c, read)
        })
        .await
    }

    /// What `status` shows of the backups at `now`.
    pub async fn backup_status(&self, now: SystemTime) -> Result<BackupStatus, Error> {
        self.run(Again::Always, |mut c| async move {
            let read = async {
                let tx = read_only(&mut c).await?;
                let status = backup_status(&tx, now).await?;
                end_read(tx).await?;
                Ok(status)
            }
            .await;
            (c, read)
        })
        .await
    }

    /// The last insert day of the last run of `month` (YYYYMM) for the table `table`, also of a run that found nothing
    /// to write. `None` before the first one, and for a position that this binary cannot read.
    pub async fn month_run(&self, table: &str, month: u32) -> Result<Option<u16>, Error> {
        Ok(self.month_runs(table).await?.get(&month).copied())
    }

    /// `month_run` of every month that had a run for the table `table`.
    pub async fn month_runs(&self, table: &str) -> Result<BTreeMap<u32, u16>, Error> {
        let name = &monthly(table);
        let runs = self
            .run(Again::Always, |c| async move {
                let runs = position(&c, name).await;
                (c, runs)
            })
            .await?;
        let runs = runs.as_ref().and_then(serde_json::Value::as_object);
        let run = |(month, day): (&String, &serde_json::Value)| {
            Some((month.parse().ok()?, day.as_u64()?.try_into().ok()?))
        };
        Ok(runs.into_iter().flatten().filter_map(run).collect())
    }

    /// The headlines of the newest insert day that had their turn.
    pub async fn headlines(&self) -> Result<Headlines, Error> {
        let mark = self
            .run(Again::Always, |c| async move {
                let mark = position(&c, HEADLINE).await;
                (c, mark)
            })
            .await?;
        Ok(mark
            .and_then(|mark| serde_json::from_value(mark).ok())
            .unwrap_or_default())
    }

    /// What the job rows say of the raises and of the import runs `imports`.
    pub async fn raises(&self, imports: &[u16]) -> Result<Raises, Error> {
        self.run(Again::Always, |c| async move {
            let raises = raises(&c, imports).await;
            (c, raises)
        })
        .await
    }

    /// The facts of the backup rules at `now`. Without a backup target the rules do not exist and maintain does not ask.
    pub async fn backup_facts(&self, now: SystemTime) -> Result<BackupFacts, Error> {
        self.run(Again::Always, |c| async move {
            let facts = backup_facts(&c, now).await;
            (c, facts)
        })
        .await
    }

    /// maintain sees a backup target at `at`: writes the job row `backup` in state `queued` with `started` = `at`,
    /// unless one is there or a backup run is `done` (docs/spec/data.md#postgresql, "Backup runs"), so `BackupLate`
    /// counts from the first sight, also after a restart. A row later than `at` comes from a clock that was ahead: a
    /// `done` one counts as none, and a `queued` one gets the time `at`. maintain calls it at each tick with a target:
    /// `true` for the call that wrote the row. A call whose answer was lost runs again and then answers `false`.
    pub async fn backup_target_seen(&self, at: SystemTime) -> Result<bool, Error> {
        self.run(Again::Always, |c| async move {
            let written = backup_target_seen(&c, at).await;
            (c, written)
        })
        .await
    }
}
