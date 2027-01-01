//! `job`: the runs and the positions of the jobs, by name (docs/spec/data.md#postgresql). A name has at most one
//! `queued` row (the index `job_queued`), so two writers at once queue one row and neither fails. The newest row of a
//! name is the one with the largest id.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::time::SystemTime;

use bigbrotr_core::doc::FailedWhy;
use bigbrotr_core::{RelayId, Window, clock};
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use super::open_epoch::BodyWriter;
use super::{get, json, text_enum};
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, Store, pg_error};

/// The job of the compaction (`ops::compact`), which keeps one row.
pub(crate) const COMPACT: &str = "compact";
/// The key of its checkpoint with the end, Unix ms, of the first of the last runs that each left a partition; absent
/// when the last run left none.
pub(crate) const WAITS_SINCE: &str = "waits_since";

/// One row for each import that was undone, below zero: the events that went with it (`went`).
pub(crate) const RECOUNT: &str = "recount";
/// The first part of the name of a row of `relay sync` (docs/spec/collect.md#relay-sync): `sync:<relay id>:<from>-<to>`.
const SYNC: &str = "sync:";
/// The job of the seed: one `done` row per release whose shipped list was seeded (docs/spec/census.md#sources).
const SEED: &str = "discover:seed";

text_enum! {
    State {
        Queued = "queued",
        Running = "running",
        Done = "done",
        Failed = "failed",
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

/// The window of the row `id`, which waits or runs, ended at `at`: `done`, or `failed` with the word of what ended its last
/// reading in the checkpoint, when it had one.
pub async fn sync_ends(
    store: &Store,
    id: i64,
    (done, why): (bool, Option<&str>),
    at: SystemTime,
) -> Result<(), Error> {
    let state = if done { State::Done } else { State::Failed };
    let last = why.filter(|_| !done);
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

/// The import that started first of those that did not end, and the insert day of its start: its cut block can have events
/// with no copy. `None` with no such import.
pub async fn first_unended(c: &impl GenericClient) -> Result<Option<(BodyWriter, i32)>, Error> {
    let at = "read the imports that did not end";
    let sql = "SELECT name, floor(extract(epoch FROM started) / 86400)::integer FROM job \
               WHERE name LIKE 'import:%' AND state IN ('running', 'failed') AND started IS NOT NULL ORDER BY started LIMIT 1";
    let row = c.query_opt(sql, &[]).await.map_err(pg_error(at))?;
    row.map(|r| Ok((get(&r, 0, at)?, get(&r, 1, at)?)))
        .transpose()
}

/// What the job row of an import run says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRow {
    /// `running` also when the process of the run went before its end; `failed` when it reads its source again
    /// (`import_is_undone`).
    pub state: State,
    /// `imports.source`; `None` for a run that wrote no checkpoint yet.
    pub source: Option<String>,
    pub started: Option<SystemTime>,
}

/// The job row of the import run `run`; `None` for a number that no run has.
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
    /// No line of it was wrong.
    pub ok: Option<bool>,
}

/// `None` before the first import. A row that this build cannot read is none.
pub async fn last_import(c: &impl GenericClient) -> Result<Option<LastImport>, Error> {
    let at = "read the last import";
    let row = c
        .query_opt(
            "SELECT substring(name FROM '^import:([0-9]+)$')::integer, checkpoint -> 'source' ->> 'name', \
               (checkpoint ->> 'started_ms')::bigint AS started_ms, CASE WHEN state = 'done' THEN ended END, \
               (checkpoint ->> 'new')::bigint, \
               CASE WHEN state = 'done' THEN coalesce((checkpoint ->> 'ok')::boolean, true) END \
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

/// A block of the import `run` that was cut, and that somebody finished from the tray, brought `new` events. The run reads
/// that block again when it goes on, and finds them stored: the key `finished` tells it that they are its own.
pub(crate) async fn finished(
    c: &impl GenericClient,
    run: NonZeroU16,
    new: u64,
) -> Result<(), Error> {
    let sql = "UPDATE job SET checkpoint = checkpoint || jsonb_build_object( \
                 'new', (checkpoint ->> 'new')::bigint + $2::bigint, \
                 'finished', coalesce((checkpoint ->> 'finished')::bigint, 0) + $2::bigint) WHERE name = $1";
    let name = BodyWriter::Import(run).to_string();
    let done = c.execute(sql, &[&name, &bigint(new)]).await;
    done.map(drop)
        .map_err(pg_error("count the events of a cut block"))
}

/// What `finished` counted and no block of the import has taken up.
pub(crate) async fn finished_of(c: &impl GenericClient, id: i64) -> Result<u64, Error> {
    let at = "read what a cut block left";
    let sql = "SELECT coalesce((checkpoint ->> 'finished')::bigint, 0) FROM job WHERE id = $1";
    let row = c.query_one(sql, &[&id]).await.map_err(pg_error(at))?;
    get(&row, 0, at).map(|n: i64| u64::try_from(n).unwrap_or(0))
}

fn bigint(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Takes the `n` events that went with an undone import out of the number of those that the record got. Once for a removal,
/// also when it begins again: what a copy brought back was not counted when it came.
pub async fn went(c: &impl GenericClient, removal: i32, n: u64) -> Result<(), Error> {
    let n = bigint(n);
    c.execute(
        "INSERT INTO job (name, args, state, started, ended) \
         SELECT $1, jsonb_build_object('events', -$2::bigint, 'removal', $3::integer), 'done', $4::timestamptz, $4::timestamptz \
         WHERE $2::bigint <> 0 AND NOT EXISTS (SELECT 1 FROM job WHERE name = $1 AND (args ->> 'removal')::integer = $3)",
        &[&RECOUNT, &n, &removal, &clock::now()],
    )
    .await
    .map_err(pg_error("lower the number of the stored events"))?;
    Ok(())
}

/// After a restore each import that had not ended reads its source from the start: its checkpoint can be of rows that came
/// after the last day that is back.
pub(crate) async fn start_over(c: &impl GenericClient) -> Result<(), Error> {
    let sql = "UPDATE job SET state = 'failed', ended = $1 WHERE starts_with(name, 'import:') AND state = 'running'";
    let done = c.execute(sql, &[&clock::now()]).await;
    done.map(drop)
        .map_err(pg_error("set the open imports back to their start"))
}

/// The import `run` is undone: when a person takes that back, it reads its source from the start.
pub async fn import_is_undone(c: &impl GenericClient, run: NonZeroU16) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET state = 'failed', ended = $2 WHERE name = $1 AND state = 'running'",
        &[&BodyWriter::Import(run).to_string(), &clock::now()],
    )
    .await
    .map_err(pg_error("end the job row of an undone import"))?;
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

/// After a restore, which makes each statistics table again: a run that failed before it is over
/// (docs/spec/statistics.md#failed).
pub(crate) async fn without_failures(c: &impl GenericClient) -> Result<(), Error> {
    c.execute("DELETE FROM job WHERE starts_with(name, $1)", &[&FAILED])
        .await
        .map_err(pg_error("end the failures of the statistics of a restore"))?;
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

/// How far the jobs of maintain are (docs/spec/flow.md#metrics), from one committed state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsDone {
    /// The lowest `done_insert_day` of the tables of the day job that hold a day; `None`: none of them does.
    pub day: Option<i32>,
    /// The end, Unix ms, of the first daily compaction that left a partition; `None`: the last one left none.
    pub waits_since: Option<i64>,
    /// The last state that was saved.
    pub saved: Option<SystemTime>,
    /// The derived tables that are not whole, statistics and read indexes, each since when, the oldest first.
    pub incomplete: Vec<(String, SystemTime)>,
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
) -> Result<JobsDone, Error> {
    let at = "read how far the jobs are";
    let row = c
        .query_one(
            "SELECT (SELECT min(done_insert_day) FROM derived WHERE tbl = ANY($1) AND done_insert_day > 0), \
                    (SELECT checkpoint -> $3 FROM job WHERE name = $2 ORDER BY id DESC LIMIT 1), \
                    (SELECT saved_at FROM installation WHERE one), \
                    ARRAY(SELECT tbl FROM derived WHERE state <> 'ok' ORDER BY coalesce(since, updated), tbl), \
                    ARRAY(SELECT coalesce(since, updated) FROM derived WHERE state <> 'ok' \
                          ORDER BY coalesce(since, updated), tbl), \
                    (SELECT jsonb_object_agg(name, checkpoint -> $5) FROM job \
                     WHERE name = ANY($4) AND checkpoint -> $5 IS NOT NULL)",
            &[
                &tables,
                &COMPACT,
                &WAITS_SINCE,
                &jobs,
                &STARTS,
            ],
        )
        .await
        .map_err(pg_error(at))?;
    Ok(JobsDone {
        day: get(&row, 0, at)?,
        waits_since: json(&row, 1, at)?.and_then(|v| v.as_i64()),
        saved: get(&row, 2, at)?,
        incomplete: get::<Vec<String>>(&row, 3, at)?
            .into_iter()
            .zip(get::<Vec<SystemTime>>(&row, 4, at)?)
            .collect(),
        starts: json(&row, 5, at)?
            .as_ref()
            .and_then(|all| all.as_object())
            .into_iter()
            .flatten()
            .filter_map(|(job, starts)| Some((job.clone(), starts.as_i64()?)))
            .collect(),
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

    /// How far the jobs of maintain are; `tables`: those of the day job of this build, and `jobs` those whose
    /// starts are asked. A row of another one does not count.
    pub async fn jobs_done(&self, tables: &[&str], jobs: &[&str]) -> Result<JobsDone, Error> {
        self.run(Again::Always, |c| async move {
            let done = jobs_done(&c, tables, jobs).await;
            (c, done)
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
}
