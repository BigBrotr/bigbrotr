//! `bigbrotr prune --before YYYY-MM` (docs/spec/cli.md#prune, docs/spec/config.md#prune, docs/spec/data.md#prune):
//! drops the whole `created_at` months before a month from `sightings` and `events`, and the `asked_at` months before
//! it from `samples`, under the advisory lock `prune`, in the steps of docs/spec/data.md#prune-restart. The
//! `prune_log` row is written first, so a removed window answers `unknown` with the reason `removed` from step 0 on.
//! A drop waits for no go-ahead of the governor: it is the way out of a full disk (docs/spec/flow.md#disk). Every
//! step that removes events runs inside the pause of collect (docs/spec/collect.md#prune-pause): the advisory lock
//! `prune_pause`, a new token of the collect fence, and a writer of collect that has stopped.

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Hooks, Marks, gigabytes, thousands};
use crate::pg::Again;
use crate::pg::lock::{self, JobLock, Key};
use crate::pg::rows::repeats;
use crate::{Error, Store, ch_error, pg_error};

pub use crate::calendar::Month;

/// The first and the last month that `--before` takes: the partition expression of `events` and `sightings` puts every
/// `created_at` before 2020 in the partition 0 and from 2040 in the partition 1 (docs/spec/data.md#partitions), and a
/// drop removes a partition whole, never a part of it.
const FIRST: Month = Month::new(2020, 1);
const LAST: Month = Month::new(2040, 1);
/// The partition of every `created_at` before 2020.
const BEFORE_2020: u32 = 0;
/// The partition of every `created_at` from 2040.
const FROM_2040: u32 = 1;

/// What `since` of `bigbrotr.toml` asks history for, resolved at the call: the binary reads the file
/// (docs/spec/config.md#time-window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// `since = "all"`: no lower bound.
    All,
    /// `since = "none"`: live only, no history.
    LiveOnly,
    /// History asks from this second on, Unix seconds UTC: the first second of the day of `since`.
    From(u64),
}

/// The arguments of `bigbrotr prune` (docs/spec/cli.md#prune). Outside a terminal the confirmation is `--confirm`;
/// on a terminal the binary asks the month and puts the answer there.
#[derive(clap::Args, Debug)]
pub struct Args {
    /// Drop the whole created_at months before this month
    #[arg(long, value_name = "YYYY-MM", value_parser = Month::parse)]
    pub before: Month,
    /// Print the plan and change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// The month again, to confirm
    #[arg(long, value_name = "YYYY-MM")]
    pub confirm: Option<String>,
    /// What `since` of the file asks history for. The binary reads the file and sets it; `None` refuses.
    #[arg(skip)]
    pub since: Option<History>,
}

pub(super) async fn run(store: &Store, args: Args) -> Result<PruneDoc, Error> {
    let Some(since) = args.since else {
        return Err(Error::PruneRefused {
            reason: "the since of [collect] in bigbrotr.toml was not read, so prune cannot tell whether history \
                     would fetch these months again"
                .to_owned(),
            fix: "bigbrotr config check".to_owned(),
        });
    };
    before(
        store,
        args.before,
        since,
        args.confirm.as_deref(),
        args.dry_run,
    )
    .await
}

/// `bigbrotr.prune/1`: what one `prune --before` planned and did.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct PruneDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: PruneFormat,
    pub ok: bool,
    /// The first month kept, `YYYY-MM`.
    pub before: String,
    pub dry_run: bool,
    /// The `created_at` months removed from `events` and `sightings`, as the partition values `YYYYMM`; 0 is every
    /// `created_at` before 2020. These are the months of the `prune_log` row: the `removed` marker.
    pub months: Vec<u32>,
    /// The `asked_at` months removed from `samples`, `YYYYMM`.
    pub samples_months: Vec<u32>,
    /// Rows of the dropped partitions, before any merge.
    pub rows: u64,
    /// Bytes on disk of the dropped partitions.
    pub bytes: u64,
    /// The `prune_log` id of this action; `null` in a dry run or with no `created_at` month to drop (a drop of
    /// `samples` alone needs no marker).
    pub id: Option<u64>,
    /// The `prune_log` ids of the actions that had stopped in the middle and that this run finished first.
    pub finished: Vec<u64>,
    /// The jobs queued for maintain: one `rebuild:<locator>` per locator.
    pub rebuilds: Vec<String>,
    /// Free bytes of the record volume after the drop; `null` in a dry run.
    pub free_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum PruneFormat {
    #[serde(rename = "bigbrotr.prune/1")]
    V1,
}

/// The tables that `--before` drops from, in the order of the steps: the rows that point to an event (step 2), then the
/// events (step 3). `transitions` joins step 2 at v0.5.
const TABLES: [&str; 3] = ["sightings", "samples", "events"];
/// The locators, rebuilt by maintain for the removed months (docs/spec/data.md#prune, the `removed` marker).
const LOCATORS: [&str; 4] = ["id_index", "tags", "by_time", "by_author"];
/// Every statement that removes a partition passes the engine's drop limits (docs/spec/data.md#drop-limits).
const NO_DROP_LIMIT: &str = "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";
/// The longest wait for the writer of collect to stop inside the pause: doctor's bound (docs/spec/collect.md#prune-pause,
/// step 3).
const STOP_WAIT: Duration = Duration::from_secs(300);
/// The time between two reads of the collect lock and of the chain inserts in that wait.
const STOP_POLL: Duration = Duration::from_millis(100);

/// `prune --before month`: refuses while `since` asks history for a month before `month` or the confirmation is not
/// the month, finishes an action that stopped in the middle, plans the drop from `system.parts`, and with
/// `dry_run` changes nothing; else it pauses collect and runs the steps, and returns what it removed.
/// `Err(CollectLocked)` when the writer of collect has not stopped in 300 s: no row is written and nothing removed.
pub async fn before(
    store: &Store,
    month: Month,
    since: History,
    confirm: Option<&str>,
    dry_run: bool,
) -> Result<PruneDoc, Error> {
    act(store, month, since, confirm, dry_run, Hooks::default()).await
}

/// `before`, confirmed, with the hooks of a test at the steps: a `Halt` at step `s` acts once step `s` is logged (with
/// only `samples` months no row is logged: step 0 is then the point before the drop); `bound` in place of the 300 s
/// of the wait for the writer of collect to stop.
#[cfg(feature = "testkit")]
pub async fn before_with(
    store: &Store,
    month: Month,
    since: History,
    hooks: Hooks<'_, u8>,
) -> Result<PruneDoc, Error> {
    let confirm = month.to_string();
    act(store, month, since, Some(&confirm), false, hooks).await
}

async fn act(
    store: &Store,
    month: Month,
    since: History,
    confirm: Option<&str>,
    dry_run: bool,
    mut hooks: Hooks<'_, u8>,
) -> Result<PruneDoc, Error> {
    refuse(month, since, confirm, dry_run)?;
    if dry_run {
        let plan = Plan::read(store, month).await?;
        return Ok(plan.doc(month, true, None, Vec::new(), Vec::new(), None));
    }
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let mut finish = Hooks {
        bound: hooks.bound,
        halt: None,
    };
    let finished = finish_locked(store, &lock, &mut finish).await?;
    let plan = Plan::read(store, month).await?;
    if plan.months.is_empty() {
        // Only `samples` months, or nothing: a drop of `samples` needs no row, and a run that stops before it is
        // done again whole by the next prune.
        if !hooks.halted(|&s| s == 0).await {
            drop_partitions(store, &lock, "samples", &plan.samples_months).await?;
        }
        lock.release().await?;
        let free = if plan.samples_months.is_empty() {
            None
        } else {
            Some(crate::disk::volume(store).await?.free)
        };
        return Ok(plan.doc(month, false, None, finished, Vec::new(), free));
    }
    // Before the row of step 0: a prune that gives up in the wait has written nothing (docs/spec/collect.md#prune-pause).
    let pause = Pause::take(store, hooks.bound.unwrap_or(STOP_WAIT)).await?;
    let mut run = Run::start(store, &lock, &plan.months).await?;
    let rebuilds = steps(store, &lock, pause, &mut run, &mut hooks).await?;
    lock.release().await?;
    let free = crate::disk::volume(store).await?.free;
    Ok(Plan {
        rows: run.rows,
        ..plan
    }
    .doc(month, false, Some(run.id), finished, rebuilds, Some(free)))
}

/// The checks that need no engine: a refusal is exit 2 and changes nothing.
fn refuse(month: Month, since: History, confirm: Option<&str>, dry_run: bool) -> Result<(), Error> {
    if month < FIRST {
        return Err(Error::PruneRefused {
            reason: format!(
                "--before {month}: every created_at before 2020 is one partition of the record, and prune drops whole \
                 partitions"
            ),
            fix: "bigbrotr prune --before 2020-01 (or a later month)".to_owned(),
        });
    }
    if month > LAST {
        return Err(Error::PruneRefused {
            reason: format!(
                "--before {month}: every created_at from 2040 is one partition of the record, and prune drops whole \
                 partitions"
            ),
            fix: "bigbrotr prune --before 2040-01 (or an earlier month)".to_owned(),
        });
    }
    let asks = match since {
        History::All => Some("since = \"all\" asks"),
        History::LiveOnly => None,
        History::From(s) => (s < month.start_s()).then_some("since asks"),
    };
    if let Some(written) = asks {
        return Err(Error::PruneRefused {
            reason: format!(
                "bigbrotr.toml still collects this period: {written} history for months before {month}. Deleting them \
                 now would let history fetch them again. Move since forward first, then run prune"
            ),
            fix: format!(
                "since = \"{month}-01\"   (then: bigbrotr config check, docker compose restart collect)"
            ),
        });
    }
    if !dry_run && confirm != Some(month.to_string().as_str()) {
        return Err(Error::PruneRefused {
            reason: match confirm {
                None => format!("prune deletes; outside a terminal it needs --confirm={month}"),
                Some(other) => format!("--confirm={other} is not the month {month}"),
            },
            fix: format!("bigbrotr prune --before {month} --confirm={month}"),
        });
    }
    Ok(())
}

/// The user of the store may drop partitions of each table: `collect` and `census` may not, and a `prune_log` row that
/// they could write would mark months removed that no step removes.
async fn can_drop(store: &Store) -> Result<(), Error> {
    let ch = store.clickhouse();
    for table in TABLES {
        let granted: u8 = ch
            .query(&format!("CHECK GRANT ALTER DELETE ON `{table}`"))
            .fetch_one()
            .await
            .map_err(ch_error("check the grant to drop partitions"))?;
        if granted != 1 {
            let user: String = ch
                .query("SELECT currentUser()")
                .fetch_one()
                .await
                .map_err(ch_error("read the user"))?;
            return Err(Error::PruneRefused {
                reason: format!(
                    "the ClickHouse user {user} may not drop partitions of {table}; only the admin user prunes"
                ),
                fix: "run bigbrotr prune with the admin user in BIGBROTR_CLICKHOUSE_URL".to_owned(),
            });
        }
    }
    Ok(())
}

/// What a drop before a month removes, from the active parts of `system.parts`.
struct Plan {
    months: Vec<u32>,
    samples_months: Vec<u32>,
    rows: u64,
    bytes: u64,
}

impl Plan {
    async fn read(store: &Store, month: Month) -> Result<Plan, Error> {
        let parts = parts(store, &TABLES).await?;
        let before = |table: &str, v: u32| match table {
            "samples" => v < month.value(),
            _ => v == BEFORE_2020 || (v != FROM_2040 && v < month.value()),
        };
        let gone: Vec<&Part> = parts.iter().filter(|p| before(&p.table, p.value)).collect();
        let mut samples_months: Vec<u32> = gone
            .iter()
            .filter(|p| p.table == "samples")
            .map(|p| p.value)
            .collect();
        samples_months.sort_unstable();
        samples_months.dedup();
        // The months of the marker run without a hole from the oldest month removed to the month before `month`, so
        // the first month kept is the one after the last month of the row: a restart reads it from there.
        // A `samples` month needs no marker (docs/spec/data.md#prune): only `events` and `sightings` start it, so no
        // event month that held nothing reads `removed`.
        let record: Vec<&&Part> = gone.iter().filter(|p| p.table != "samples").collect();
        let oldest = record.iter().map(|p| p.value.max(FIRST.value())).min();
        let mut months = Vec::new();
        if record.iter().any(|p| p.value == BEFORE_2020) {
            months.push(BEFORE_2020);
        }
        if let Some(oldest) = oldest {
            let mut m = Month::of_value(oldest);
            while m < month {
                months.push(m.value());
                m = m.next();
            }
        }
        Ok(Plan {
            months,
            samples_months,
            rows: gone.iter().map(|p| p.rows).sum(),
            bytes: gone.iter().map(|p| p.bytes).sum(),
        })
    }

    fn doc(
        self,
        month: Month,
        dry_run: bool,
        id: Option<u64>,
        finished: Vec<u64>,
        rebuilds: Vec<String>,
        free_bytes: Option<u64>,
    ) -> PruneDoc {
        PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            before: month.to_string(),
            dry_run,
            months: self.months,
            samples_months: self.samples_months,
            rows: self.rows,
            bytes: self.bytes,
            id,
            finished,
            rebuilds,
            free_bytes,
        }
    }
}

/// The first month kept by an action whose marker holds `months`: the month after its last one.
fn kept_from(months: &[u32]) -> Option<Month> {
    match months.iter().max() {
        None => None,
        Some(&BEFORE_2020) => Some(FIRST),
        Some(&v) => Some(Month::of_value(v).next()),
    }
}

/// The active parts of one partition of a table, summed.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct Part {
    table: String,
    value: u32,
    rows: u64,
    bytes: u64,
}

async fn parts(store: &Store, tables: &[&str]) -> Result<Vec<Part>, Error> {
    store
        .clickhouse()
        .query(
            "SELECT table, toUInt32(partition_id) AS value, sum(rows) AS rows, sum(bytes_on_disk) AS bytes FROM system.parts \
             WHERE active AND database = currentDatabase() AND has(?, table) GROUP BY table, value",
        )
        .bind(tables)
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions"))
}

/// The advisory lock `prune`, on a PostgreSQL session of its own that holds it until `release`; a crash or an error
/// ends the session and frees it. So do a PostgreSQL restart and a terminated backend while the action runs: then a
/// second action can take it, and this one must stop: each function that changes the record, the row or the job
/// queue takes the lock and calls `prove` before its statement, so no caller can leave the proof out.
struct Lock(JobLock);

impl Lock {
    /// `Err(PruneRunning)` while another process holds it.
    async fn take(store: &Store) -> Result<Lock, Error> {
        if let Some(lock) = JobLock::try_take(store, Key::PRUNE).await? {
            return Ok(Lock(lock));
        }
        let detail = match Run::running(store).await?.first() {
            Some(r) => format!("{}, in another process", r.progress()),
            None => "another process holds the prune lock".to_owned(),
        };
        Err(Error::PruneRunning { detail })
    }

    /// Proves that the lock is still held (docs/spec/data.md#prune-restart). The client never connects again and
    /// only `release` frees the lock on its session, so an answer proves that the session has held the lock since
    /// `take`. With no answer (a PostgreSQL restart, a terminated backend) another action can hold the lock now, so
    /// this one stops with exit 1 and leaves the row as logged: the next start finishes it.
    async fn prove(&self) -> Result<(), Error> {
        self.0
            .prove("prove the prune lock: its session ended, so another action can run; this one stopped")
            .await
    }

    /// Frees the lock before the session ends, so that the next action of this process takes it at once.
    async fn release(self) -> Result<(), Error> {
        self.0.release("free the prune lock").await
    }
}

/// Runs the next steps of every action that stopped in the middle (`prune_log` `running`): maintain calls it at start,
/// before its first job (docs/spec/data.md#prune-restart). Returns the ids it finished; `Err(PruneRunning)` while
/// the action still runs in another process; `Err(CollectLocked)` when the writer of collect has not stopped in 300 s,
/// with each row as it was.
pub async fn finish_running(store: &Store) -> Result<Vec<u64>, Error> {
    finish_running_with(store, Hooks::default()).await
}

/// `finish_running` with the hooks of a test: a `Halt` at step `s` acts once step `s` of a row is logged; `bound` in
/// place of the 300 s of the wait for the writer of collect to stop.
pub async fn finish_running_with(
    store: &Store,
    mut hooks: Hooks<'_, u8>,
) -> Result<Vec<u64>, Error> {
    if Run::running(store).await?.is_empty() {
        return Ok(Vec::new());
    }
    // A user that may not drop changes nothing, the pause and the fence token included.
    can_drop(store).await?;
    let lock = Lock::take(store).await?;
    let finished = finish_locked(store, &lock, &mut hooks).await?;
    lock.release().await?;
    Ok(finished)
}

/// Under the lock, the `running` rows are actions that stopped: none runs now. Their steps remove events, so each row
/// runs inside a pause of its own, which its end proves and frees; at the bound of its wait the error returns with the
/// row as it was (docs/spec/collect.md#prune-pause, steps 3 and 4).
async fn finish_locked(
    store: &Store,
    lock: &Lock,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Vec<u64>, Error> {
    let mut finished = Vec::new();
    for mut run in Run::running(store).await? {
        let pause = Pause::take(store, hooks.bound.unwrap_or(STOP_WAIT)).await?;
        tracing::info!(
            id = run.id,
            step = run.step,
            "finishing a prune that stopped in the middle"
        );
        steps(store, lock, pause, &mut run, hooks).await?;
        finished.push(run.id);
    }
    Ok(finished)
}

/// Whether a session holds the advisory lock `prune_pause` of this database: collect pauses while one does
/// (docs/spec/collect.md#prune-pause).
pub async fn pause_held(store: &Store) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            lock::held(pg, Key::PRUNE_PAUSE).await
        })
        .await
}

/// The pause of collect (docs/spec/collect.md#prune-pause): the advisory lock `prune_pause` on a PostgreSQL session of
/// its own, taken under the lock `prune`. A crash or a dropped `Pause` ends the session and frees it, so collect never
/// waits for a dead prune.
struct Pause(JobLock);

impl Pause {
    /// Takes `prune_pause`, replaces the token of the collect fence, then waits until the writer of collect has
    /// stopped. At `bound`, or at an error after the take, it frees the lock and returns the error: no step has run.
    async fn take(store: &Store, bound: Duration) -> Result<Pause, Error> {
        let pause = Pause(JobLock::take(store, Key::PRUNE_PAUSE).await?);
        // The token before the first read of the collect lock: a writer that takes its lock after that read finds
        // the new token, and one that took it before is the holder that the wait sees (docs/spec/collect.md#collect-fence).
        let stopped = async {
            store.fence_collect().await?;
            writer_stopped(store, bound).await
        };
        match stopped.await {
            Ok(()) => Ok(pause),
            Err(e) => {
                pause.free().await;
                Err(e)
            }
        }
    }

    /// Frees the lock on its session and proves that this session held it from `take` on: PostgreSQL frees a session
    /// lock only at the unlock or at the end of the session, and this client never connects again. An error (the
    /// answer false, or a session that ended) means that collect could resume while the steps ran: the caller writes
    /// no `done`, and the next start finishes the row inside a new pause (docs/spec/collect.md#prune-pause, step 4).
    async fn prove(self) -> Result<(), Error> {
        self.0
            .release(
                "prove the pause of collect: its session did not hold it to the end, so collect could resume during \
                 the steps with a map that holds a removed id; the row stays running and the next prune or start of \
                 maintain finishes it",
            )
            .await
    }

    /// Frees the lock on its session where no step ran. An error means that the session has ended, and the lock
    /// with it.
    async fn free(self) {
        if let Err(e) = self.0.release("free prune_pause").await {
            tracing::warn!(error = %e, "free prune_pause: its session has ended, and the lock with it");
        }
    }
}

/// Waits until the writer of collect has stopped: no session holds the collect lock and no insert with a chain id
/// runs (docs/spec/data.md#writer-stopped). The lock first: an insert that a start sends after the free lock was
/// read belongs to a writer that took the lock after the new fence token and reads `prune_pause` before it writes.
/// A writer that has stopped at the call passes also with a `bound` of 0. Each read has the bound `STOP_WAIT`
/// whatever `bound` is, so a hung read never hangs the prune. At `bound`: `Err(CollectLocked)`, exit 1.
async fn writer_stopped(store: &Store, bound: Duration) -> Result<(), Error> {
    let called = tokio::time::Instant::now();
    loop {
        let read = async {
            let locked = store.collect_locked().await?;
            let inserts = if locked {
                0
            } else {
                store.chain_inserts_running().await?
            };
            Ok::<_, Error>((locked, inserts))
        };
        let (locked, inserts) = tokio::time::timeout(STOP_WAIT, read)
            .await
            .map_err(|_| Error::CollectLocked)??;
        if !locked && inserts == 0 {
            return Ok(());
        }
        let waited = called.elapsed();
        if waited >= bound {
            tracing::warn!(
                collect_lock = locked,
                chain_inserts = inserts,
                waited_s = waited.as_secs(),
                "the writer of collect did not stop; the prune removed nothing more"
            );
            return Err(Error::CollectLocked);
        }
        tokio::time::sleep(STOP_POLL.min(bound - waited)).await;
    }
}

/// One `months` action as its `prune_log` row holds it.
#[derive(Clone, Debug)]
pub(super) struct Run {
    pub(super) id: u64,
    at_ms: i64,
    pub(super) months: Vec<u32>,
    pub(super) step: u8,
    rows: u64,
    updated_ms: i64,
}

#[derive(clickhouse::Row, Deserialize)]
struct LogRow {
    id: u64,
    at_ms: i64,
    arg: String,
    step: u8,
    rows: u64,
    updated_ms: i64,
}

impl Run {
    /// The `running` rows, oldest first. Only the form `months` exists before v0.4.
    pub(super) async fn running(store: &Store) -> Result<Vec<Run>, Error> {
        let rows: Vec<LogRow> = store
            .clickhouse()
            .query(
                "SELECT id, toUnixTimestamp64Milli(at) AS at_ms, arg, step, rows, toUnixTimestamp64Milli(updated) AS updated_ms \
                 FROM prune_log FINAL WHERE state = 'running' AND what = 'months' ORDER BY id",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the running prune actions"))?;
        rows.into_iter()
            .map(|r| {
                let months: Vec<u32> =
                    serde_json::from_str(&r.arg).map_err(|e| Error::PruneRefused {
                        reason: format!(
                            "prune_log row {} has an arg that is no list of months: {e}",
                            r.id
                        ),
                        fix: "open an issue and attach: bigbrotr doctor --json".to_owned(),
                    })?;
                Ok(Run {
                    id: r.id,
                    at_ms: r.at_ms,
                    months,
                    step: r.step,
                    rows: r.rows,
                    updated_ms: r.updated_ms,
                })
            })
            .collect()
    }

    /// Step 0: a new id, one above every id of `prune_log` (one action at a time, under the lock), and the row
    /// `running`, step 0: from here the months read `removed`.
    async fn start(store: &Store, lock: &Lock, months: &[u32]) -> Result<Run, Error> {
        let last: u64 = store
            .clickhouse()
            .query("SELECT max(id) FROM prune_log")
            .fetch_one()
            .await
            .map_err(ch_error("read the last prune id"))?;
        let now = now_ms();
        let mut run = Run {
            id: last + 1,
            at_ms: now,
            months: months.to_vec(),
            step: 0,
            rows: 0,
            updated_ms: now - 1,
        };
        run.log(store, lock, "running").await?;
        Ok(run)
    }

    /// A new version of the row, under a proof of the lock: `updated` is the version, so each write is later than the
    /// one before.
    async fn log(&mut self, store: &Store, lock: &Lock, state: &str) -> Result<(), Error> {
        lock.prove().await?;
        self.updated_ms = now_ms().max(self.updated_ms + 1);
        let arg = serde_json::to_string(&self.months).unwrap_or_default();
        store
            .clickhouse()
            .query(
                "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
                 SELECT ?, fromUnixTimestamp64Milli(?), 'months', ?, ?, ?, ?, ?, fromUnixTimestamp64Milli(?)",
            )
            .bind(self.id)
            .bind(self.at_ms)
            .bind(arg)
            .bind(TABLES.to_vec())
            .bind(state)
            .bind(self.step)
            .bind(self.rows)
            .bind(self.updated_ms)
            .execute()
            .await
            .map_err(ch_error("write the prune_log row"))
    }

    /// `months 2024-11 → 2024-12, step 2 of 3`: the words of doctor's warning.
    pub(super) fn progress(&self) -> String {
        format!(
            "prune in progress: months {}, step {} of 3",
            span(&self.months),
            self.step
        )
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The steps after the last one logged, each idempotent: it names its partitions by the months of the row, so a step
/// that ran in part runs again whole. They run inside `pause`, which the end proves before the row `done`. Returns the
/// rebuild jobs queued.
async fn steps(
    store: &Store,
    lock: &Lock,
    pause: Pause,
    run: &mut Run,
    hooks: &mut Hooks<'_, u8>,
) -> Result<Vec<String>, Error> {
    let kept = kept_from(&run.months).unwrap_or(FIRST);
    // A kill frees the pause with its session.
    if hooks.halted(|&s| run.step >= s).await {
        pause.free().await;
        return Ok(Vec::new());
    }
    if run.step < 2 {
        let samples: Vec<u32> = parts(store, &["samples"])
            .await?
            .iter()
            .map(|p| p.value)
            .filter(|v| *v < kept.value())
            .collect();
        run.rows += drop_partitions(store, lock, "sightings", &run.months).await?;
        run.rows += drop_partitions(store, lock, "samples", &samples).await?;
        run.step = 2;
        run.log(store, lock, "running").await?;
        if hooks.halted(|&s| run.step >= s).await {
            pause.free().await;
            return Ok(Vec::new());
        }
    }
    if run.step < 3 {
        // The row says step 3 right after the drop, before the delete of `torn`: a restart from step 3 does not drop
        // the partitions again, so it keeps the rows that collect wrote into them since.
        run.rows += drop_partitions(store, lock, "events", &run.months).await?;
        run.step = 3;
        run.log(store, lock, "running").await?;
        if hooks.halted(|&s| run.step >= s).await {
            pause.free().await;
            return Ok(Vec::new());
        }
    }
    run.rows += torn(store, lock, run, kept).await?;
    // The delete of the end is the last change of the record: only a pause held since its take lets the row say `done`.
    pause.prove().await?;
    let rebuilds = queue_rebuilds(store, lock, run).await?;
    run.log(store, lock, "done").await?;
    Ok(rebuilds)
}

/// Drops the partitions `values` of `table`, under a proof of the lock; returns the rows they held. A partition
/// already dropped is no error.
async fn drop_partitions(
    store: &Store,
    lock: &Lock,
    table: &str,
    values: &[u32],
) -> Result<u64, Error> {
    if values.is_empty() {
        return Ok(0);
    }
    let rows: u64 = parts(store, &[table])
        .await?
        .iter()
        .filter(|p| values.contains(&p.value))
        .map(|p| p.rows)
        .sum();
    let commands: Vec<String> = values
        .iter()
        .map(|v| format!("DROP PARTITION ID '{v}'"))
        .collect();
    lock.prove().await?;
    store
        .clickhouse()
        .query(&format!(
            "ALTER TABLE `{table}` {} {NO_DROP_LIMIT}",
            commands.join(", ")
        ))
        .execute()
        .await
        .map_err(ch_error(format!("drop the partitions of {table}")))?;
    Ok(rows)
}

/// The sightings of the removed months whose event is gone. The steps run inside the pause, with the writer of
/// collect stopped; but a prune killed after step 2 frees its pause, and collect then writes into the removed months
/// until `finish_running` pauses it again: a sighting of a body that step 3 then drops. A lightweight delete removes
/// them; it is idempotent, so a restart from step 3 runs it again. Returns the sightings removed: each key once, at
/// any number of unmerged copies (docs/spec/data.md#exact-counts).
async fn torn(store: &Store, lock: &Lock, run: &Run, kept: Month) -> Result<u64, Error> {
    let from = if run.months.contains(&BEFORE_2020) {
        0
    } else {
        run.months
            .iter()
            .min()
            .map_or(kept.start_s(), |v| Month::of_value(*v).start_s())
    };
    let window = format!(
        "created_at >= {from} AND created_at < {to} AND (created_at, id) NOT IN \
         (SELECT created_at, id FROM events WHERE created_at >= {from} AND created_at < {to})",
        to = kept.start_s()
    );
    let ch = store.clickhouse();
    let per_partition: Vec<(String, u64)> = ch
        .query(&format!(
            "SELECT _partition_id, uniqExact(created_at, id, relay, method, src) FROM sightings WHERE {window} \
             GROUP BY _partition_id"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the sightings whose event was dropped"))?;
    if per_partition.is_empty() {
        return Ok(0);
    }
    lock.prove().await?;
    ch.query(&format!("DELETE FROM sightings WHERE {window}"))
        .execute()
        .await
        .map_err(ch_error("delete the sightings whose event was dropped"))?;
    // A lightweight delete frees its space when maintain compacts the partition (docs/spec/data.md#prune). The marks
    // follow their delete with no proof of their own: they name only the partitions that this delete touched.
    let at = SystemTime::now();
    for (partition, _) in &per_partition {
        if let Ok(part) = partition.parse::<i32>() {
            repeats::mark_pruned(store.postgres(), repeats::Table::Sightings, part, at).await?;
        }
    }
    Ok(per_partition.iter().map(|(_, n)| n).sum())
}

/// One `rebuild:<locator>` job per locator, unless one is already queued: a queued rebuild has not started, so it
/// reads the record after this drop. One statement, under a proof of the lock.
async fn queue_rebuilds(store: &Store, lock: &Lock, run: &Run) -> Result<Vec<String>, Error> {
    let args = serde_json::json!({ "prune": run.id, "months": run.months }).to_string();
    let names: Vec<String> = LOCATORS.iter().map(|l| format!("rebuild:{l}")).collect();
    lock.prove().await?;
    store
        .postgres()
        .execute(
            "INSERT INTO job (name, args, state) SELECT want.name, $2::text::jsonb, 'queued' \
             FROM unnest($1::text[]) AS want (name) \
             WHERE NOT EXISTS (SELECT 1 FROM job WHERE job.name = want.name AND state = 'queued')",
            &[&names, &args],
        )
        .await
        .map_err(pg_error("queue the locator rebuilds"))?;
    Ok(names)
}

/// `2024-11 → 2024-12`, `before 2020 → 2020-03`, `2024-11`.
fn span(months: &[u32]) -> String {
    let name = |v: u32| {
        if v == BEFORE_2020 {
            "before 2020".to_owned()
        } else {
            Month::of_value(v).to_string()
        }
    };
    match (months.iter().min(), months.iter().max()) {
        (Some(&a), Some(&b)) if a == b => name(a),
        (Some(&a), Some(&b)) => format!("{} → {}", name(a), name(b)),
        _ => "none".to_owned(),
    }
}

impl PruneDoc {
    /// The text for people (docs/spec/cli.md#prune).
    pub fn render(&self, marks: Marks) -> String {
        let mut s = String::new();
        for id in &self.finished {
            let _ = writeln!(
                s,
                "{} finished prune {id}, which had stopped in the middle",
                marks.ok
            );
        }
        if self.months.is_empty() && self.samples_months.is_empty() {
            let _ = writeln!(s, "{} nothing to drop before {}", marks.ok, self.before);
            return s;
        }
        if self.months.is_empty() {
            let _ = writeln!(
                s,
                "plan     drop the samples asked in {} · {} · frees at once · no created_at month before {}",
                span(&self.samples_months),
                gigabytes(self.bytes),
                self.before
            );
            let _ = match self.free_bytes {
                None => writeln!(s, "dry run: nothing was changed"),
                Some(free) => writeln!(
                    s,
                    "{} dropped {} rows of samples · {} free now",
                    marks.ok,
                    thousands(self.rows),
                    gigabytes(free)
                ),
            };
            return s;
        }
        let n = self.months.len();
        let _ = writeln!(
            s,
            "plan     drop {n} month{} {} of events, sightings, samples, locators · {} · frees at once",
            if n == 1 { "" } else { "s" },
            span(&self.months),
            gigabytes(self.bytes)
        );
        let _ = writeln!(
            s,
            "         statistics keep these rows (counts of what was observed); to remove them: bigbrotr maintain \
             rebuild <table> --drop-removed"
        );
        match self.free_bytes {
            None => {
                let _ = writeln!(s, "dry run: nothing was changed");
            }
            Some(free) => {
                let _ = writeln!(
                    s,
                    "{} dropped {n} month{} · {} rows · {} free now · marker removed for {} (presence there: unknown, \
                     removed)",
                    marks.ok,
                    if n == 1 { "" } else { "s" },
                    thousands(self.rows),
                    gigabytes(free),
                    span(&self.months)
                );
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::{FIRST, History, Month, kept_from, refuse, span};

    // Property: the first month kept is the month after the last month of the marker; the partition before 2020 keeps
    // 2020-01. Source of truth: the months that the plan writes, without a hole up to the month before --before.
    #[test]
    fn kept_after_the_marker() {
        assert_eq!(kept_from(&[202_411, 202_412]), Month::parse("2025-01").ok());
        assert_eq!(kept_from(&[0]), Some(FIRST));
        assert_eq!(kept_from(&[]), None);
        assert_eq!(span(&[0, 202_001, 202_002]), "before 2020 → 2020-02");
    }

    // Property: refused (exit 2) while since asks history for a second before the month, or the confirmation is not
    // the month; a since at the month itself, live only, or a dry run without confirmation pass. Source of truth:
    // docs/spec/config.md#prune (the stop while since asks history for months before M).
    #[test]
    fn refusal_rules() {
        let m = Month::parse("2025-01").unwrap();
        let start = m.start_s();
        let refused = |since, confirm, dry| refuse(m, since, confirm, dry).is_err();
        assert!(refused(History::All, Some("2025-01"), false));
        assert!(refused(History::All, None, true));
        assert!(refused(
            History::From(start - 86_400),
            Some("2025-01"),
            false
        ));
        assert!(!refused(History::From(start), Some("2025-01"), false));
        assert!(!refused(History::LiveOnly, Some("2025-01"), false));
        assert!(!refused(History::LiveOnly, None, true));
        assert!(refused(History::LiveOnly, None, false));
        assert!(refused(History::LiveOnly, Some("2024-12"), false));
        let early = Month::parse("2019-12").unwrap();
        assert!(refuse(early, History::LiveOnly, Some("2019-12"), false).is_err());
        let late = Month::parse("2040-02").unwrap();
        assert!(refuse(late, History::LiveOnly, Some("2040-02"), false).is_err());
        let last = Month::parse("2040-01").unwrap();
        assert!(refuse(last, History::LiveOnly, Some("2040-01"), false).is_ok());
    }
}
