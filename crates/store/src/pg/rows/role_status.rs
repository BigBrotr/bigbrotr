//! `role_status`: the status row of each role but collect, upserted by census, serve and maintain at each 10 s tick.
//! `RoleDown` judges a role by the heartbeat `at`, and `status` reads every row with ClickHouse down
//! (docs/spec/data.md#postgresql, docs/spec/flow.md#alerts, docs/spec/api.md#res-status). The row of collect is
//! `governor`.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::clock;
use serde_json::{Map, Value};
use tokio_postgres::types::{FromSql, Type};
use tokio_postgres::{GenericClient, Row};

use super::{BoxError, Json, get, json, text_enum};
use crate::coordination::Coordination;
use crate::migrations::{LOCK, SCHEMA};
use crate::pg::Again;
use crate::pg::lock::{Key, holder, holders_sql};
use crate::{Error, Store, pg_error};

text_enum! {
    /// The roles with a row here: collect writes the `governor` row instead.
    Role {
        Census = "census",
        Serve = "serve",
        Maintain = "maintain",
    }
}

text_enum! {
    /// The state that a role writes. `stale` is no word here: a reader judges it from the heartbeat.
    State {
        Running = "running",
        Idle = "idle",
        /// Written at a clean stop.
        Stopped = "stopped",
    }
}

/// One row. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq)]
pub struct RoleStatus {
    pub role: Role,
    /// The heartbeat: the time of the tick that wrote the row.
    pub at: SystemTime,
    pub state: State,
    /// The start of this run of the role.
    pub since: SystemTime,
    /// The fields of the role in `bigbrotr.status/1` but `state`, `since_ms` and `heartbeat_age_s`, e.g. `next` of
    /// maintain. A JSON object: the table refuses any other value.
    pub fields: Map<String, Value>,
}

/// A `jsonb` object read back; any other JSON value fails the read.
struct Object(Map<String, Value>);

impl<'a> FromSql<'a> for Object {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Object, BoxError> {
        match Json::from_sql(ty, raw)?.0 {
            Value::Object(m) => Ok(Object(m)),
            _ => Err("jsonb that is no object".into()),
        }
    }

    fn accepts(ty: &Type) -> bool {
        <Json as FromSql>::accepts(ty)
    }
}

/// Writes the row of `r.role`: the first tick inserts it, every later tick replaces every column. One statement, so a
/// reader sees the row of one tick whole; of two ticks of one role at once, the later commit stays.
pub async fn upsert(c: &impl GenericClient, r: &RoleStatus) -> Result<(), Error> {
    let fields = Value::Object(r.fields.clone()).to_string();
    c.execute(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES ($1, $2, $3, $4, $5::text::jsonb) \
         ON CONFLICT (role) DO UPDATE SET at = EXCLUDED.at, state = EXCLUDED.state, since = EXCLUDED.since, \
           fields = EXCLUDED.fields",
        &[&r.role.as_str(), &r.at, &r.state.as_str(), &r.since, &fields],
    )
    .await
    .map_err(pg_error("upsert a role status row"))?;
    Ok(())
}

/// A start of `role` at `at`: a row that says `stopped` says `running` from here on, with the fields of the last run but
/// `past`, which say what that run did, so the row of a start that fails grows old and `RoleDown` judges it. Any other
/// row stays as it is, so it keeps its age, and the start is one after a run with no clean stop (`unclean`), when it
/// `counts`.
pub async fn start(
    c: &impl GenericClient,
    role: Role,
    at: SystemTime,
    past: &[&str],
    counts: bool,
) -> Result<(), Error> {
    c.execute(
        &format!(
            "WITH ended AS (SELECT state = 'stopped' OR since = $2 OR NOT $4 AS clean \
                            FROM role_status WHERE role = $1), \
               started AS (UPDATE role_status SET at = $2, state = 'running', since = $2, fields = fields - $3::text[] \
                           WHERE role = $1 AND state = 'stopped') \
             {UNCLEAN}"
        ),
        &[&role.as_str(), &at, &past, &counts],
    )
    .await
    .map_err(pg_error("write the start of a role into its status row"))?;
    Ok(())
}

/// After a restore, which brings the row of maintain as it was and no statistics table: no run of the ranking is in force
/// (docs/spec/statistics.md#rank), and the word says why, by the rule of maintain, whose first tick comes later. Until
/// then nobody knows of a failed statistic: those of the backup are made again.
pub(crate) async fn without_statistics(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "UPDATE role_status SET fields = CASE WHEN jsonb_typeof(fields->'rank') = 'object' \
           THEN jsonb_set(fields, '{rank}', fields->'rank' || jsonb_build_object( \
           'in_force', NULL, 'due_ms', NULL, 'state', CASE \
             WHEN jsonb_typeof(fields->'rank'->'over') = 'object' THEN 'over_memory_bound' \
             WHEN (fields->'rank'->'last'->>'converged')::boolean THEN 'computed_anew' \
             ELSE 'no_converged_run' END)) \
           ELSE fields END - 'failed' \
         WHERE role = 'maintain'",
        &[],
    )
    .await
    .map_err(pg_error(
        "write the statistics of a restore into the row of maintain",
    ))?;
    Ok(())
}

/// The bytes that the census counted in its month (`transfer::MonthCount`); `None`: it never ran.
pub async fn census_transfer(c: &impl GenericClient) -> Result<Option<Value>, Error> {
    let at = "read the bytes of the census";
    let row = c
        .query_opt(
            "SELECT fields->'transfer' FROM role_status WHERE role = 'census'",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    row.map_or(Ok(None), |row| json(&row, 0, at))
}

/// The time in which starts after a run with no clean stop count (docs/spec/flow.md#alerts, `RoleDown`).
pub const RESTARTS_MS: i64 = 600_000;

/// Keeps the start of the role `$1` at `$2` in `role_start` when `ended` holds a run of it with no clean stop, with
/// those of the 10 min before it. A statement that is sent again finds its start there.
pub(super) const UNCLEAN: &str = "INSERT INTO role_start (role, unclean) SELECT $1::text, ARRAY[$2::timestamptz] FROM ended WHERE NOT clean \
     ON CONFLICT (role) DO UPDATE SET unclean = \
       ARRAY(SELECT t FROM unnest(role_start.unclean) t WHERE t > $2 - interval '10 min' AND t <> $2 ORDER BY t) \
         || EXCLUDED.unclean";

/// Every row, in role order, in one statement. `status` runs it in the transaction of its snapshot, so the rows come
/// from the committed state of the `governor` row it reads (docs/spec/data.md#postgresql). A role that never ran has
/// no row.
pub async fn list(c: &impl GenericClient) -> Result<Vec<RoleStatus>, Error> {
    let at = "read the role status rows";
    c.query(
        "SELECT role, at, state, since, fields FROM role_status ORDER BY role",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(RoleStatus {
            role: get(r, 0, at)?,
            at: get(r, 1, at)?,
            state: get(r, 2, at)?,
            since: get(r, 3, at)?,
            fields: get::<Object>(r, 4, at)?.0,
        })
    })
    .collect()
}

/// The processes of the roles as PostgreSQL knows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sessions {
    pub live: Live,
    /// By role, its starts after a run that did not stop cleanly, the oldest first: a crash, a kill, an error. A start
    /// after a clean stop, that of a person or of Compose, is none.
    pub unclean: BTreeMap<String, Vec<SystemTime>>,
}

impl Sessions {
    pub fn new() -> Sessions {
        Sessions::default()
    }
}

/// The roles whose process lives, by name: each holds the schema lock while it runs (`migrations::SchemaLock`), on a
/// session that PostgreSQL ends with the process. The value is the start of the session; `None` when the user of the
/// reader may not see it. A `migrate` that lives is one of them, by the lock that it holds from its start to its end; so
/// are a collect that waits for a prune, by its lock `prune_waits`, that prune itself, as [`PRUNE_PAUSE`], and a removal
/// of whole months, as [`REMOVAL`]. The value of the prune is when it last moved: it proves its lock `prune` on the
/// session of that lock before each statement that writes, and with each step.
pub type Live = BTreeMap<String, Option<SystemTime>>;

/// The name in [`Live`] of a prune that has collect wait (docs/spec/collect.md#prune-pause).
pub const PRUNE_PAUSE: &str = "prune_pause";

/// The name in [`Live`] of a `prune` or a `keep` that removes whole months: no day of the statistics is counted beside it
/// (docs/spec/data.md#prune-stats).
pub const REMOVAL: &str = "removal";

pub(crate) async fn sessions(c: &impl GenericClient) -> Result<Sessions, Error> {
    let at = "read the sessions of the roles";
    let holders = holders_sql(&SCHEMA.to_string());
    let waits = holders_sql(Key::PRUNE_WAITS.sql());
    let migrate = holders_sql(&LOCK.to_string());
    let pause = holders_sql(Key::PRUNE_PAUSE.sql());
    let prune = holders_sql(Key::PRUNE.sql());
    let [pass, day] = [Key::DAY_PASS, Key::DAY_JOB].map(|key| {
        let holders = holders_sql(key.sql());
        let name = holder(&key);
        format!(
            "(a.application_name = '{name}' AND EXISTS (SELECT 1 FROM {holders} AND l.pid = a.pid))"
        )
    });
    let unclean = c
        .query("SELECT role, unclean FROM role_start", &[])
        .await
        .map_err(pg_error(at))?;
    let live = c.query(
        &format!(
            "SELECT substr(a.application_name, 10), max(a.backend_start) FROM pg_stat_activity a \
             WHERE a.application_name LIKE 'bigbrotr %' AND (EXISTS (SELECT 1 FROM {holders} AND l.pid = a.pid) \
               OR EXISTS (SELECT 1 FROM {waits} AND l.pid = a.pid)) \
             GROUP BY 1 \
             UNION ALL \
             SELECT 'migrate', max(a.backend_start) FROM pg_stat_activity a \
             WHERE EXISTS (SELECT 1 FROM {migrate} AND l.pid = a.pid) HAVING count(*) > 0 \
             UNION ALL \
             SELECT '{PRUNE_PAUSE}', max(a.state_change) FROM pg_stat_activity a \
             WHERE EXISTS (SELECT 1 FROM {prune} AND l.pid = a.pid) HAVING EXISTS (SELECT 1 FROM {pause}) \
             UNION ALL \
             SELECT '{REMOVAL}', max(a.backend_start) FROM pg_stat_activity a WHERE {pass} OR {day} \
             HAVING count(*) > 0"
        ),
        &[],
    )
    .await
    .map_err(pg_error(at))?;
    let of = |r: &Row| {
        let started: Option<SystemTime> = get(r, 1, at)?;
        Ok((get(r, 0, at)?, started.map(clock::of_host)))
    };
    let starts = |r: &Row| Ok((get(r, 0, at)?, get(r, 1, at)?));
    Ok(Sessions {
        live: live.iter().map(of).collect::<Result<_, Error>>()?,
        unclean: unclean.iter().map(starts).collect::<Result<_, Error>>()?,
    })
}

impl Store {
    /// `Coordination::role_statuses`, with the roles whose process lives. The sessions come last: a role that starts
    /// between the two reads is alive with an old row, never dead with a new one.
    pub async fn roles_alive(&self) -> Result<(Vec<RoleStatus>, Sessions), Error> {
        self.postgres_run(Again::Always, |c| async move {
            Ok((list(c).await?, sessions(c).await?))
        })
        .await
    }
}

impl Coordination {
    /// Every row, in role order. One statement on this table alone: a lock on `batch`, which holds the chain, never
    /// holds this read as it holds `snapshot`, so collect can ask at each of its ticks.
    pub async fn role_statuses(&self) -> Result<Vec<RoleStatus>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = list(&c).await;
            (c, rows)
        })
        .await
    }
}
