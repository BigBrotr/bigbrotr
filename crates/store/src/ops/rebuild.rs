//! `rebuild <locator>`: a locator built again from `events`, one `created_at` month at a time, while the chain
//! keeps writing it (docs/spec/statistics.md#rebuild, "Locators"; docs/spec/cli.md#rebuild). Also the one SQL that
//! builds the rows of a locator, for the bodies of a writer that ended after them too (`of_bodies`).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::{clock, unix_ms};
use serde::Serialize;
use tokio_postgres::{Client, GenericClient};

use super::bulk::{self, Ids};
use super::{Hooks, PER_PARTITION, REBUILT, open_postgres};
use crate::client::{self, Query};
use crate::dedupe::fallback::{self, Key};
use crate::disk::DiskFreeMin;
use crate::governor::{self, Full};
use crate::locator::Locator;
use crate::partition;
use crate::pg::Again;
use crate::pg::rows::derived::{self, Derived, State};
use crate::pg::rows::open_epoch;
use crate::pg::rows::{batch, job};
use crate::writer::CopyDoor;
use crate::writer::doubt::in_one_go;
use crate::{Error, Store, ch_error, pg_error};

/// How often a rebuild that waits for the go-ahead asks for it again. While collect runs an ask reads one PostgreSQL row,
/// which collect writes each 10 s; with collect stopped it is one governor tick (`governor::go_ahead`).
const GO_AHEAD_POLL: Duration = Duration::from_secs(1);
/// How often `bodies_landed` reads the open epoch numbers: an epoch of collect is acknowledged about 2 s after its seal.
const OPEN_POLL: Duration = Duration::from_millis(200);
/// Every `TRUNCATE` of a rebuild passes the engine's drop limits (docs/spec/data.md#drop-limits).
pub(super) const NO_DROP_LIMIT: &str =
    "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// The rows of a locator that `events` gives (docs/spec/data.md#locators).
pub(crate) struct Rows {
    tbl: Locator,
    /// The epoch of a row of `by_arrival` as an expression over `insert_day`; empty for the other locators, which have none.
    epoch: String,
    /// The last insert day that `by_arrival` no longer holds; 0 for the other locators, which hold every day.
    gone: i32,
}

/// The key of a locator that has one row for each body, and the same of a row of `events`.
pub(super) const IDS: (&str, &str) = (
    "id8, created_at, kind, pk4",
    "toFixedString(substring(id, 1, 8), 8), created_at, kind, toFixedString(substring(pubkey, 1, 4), 4)",
);
/// Of `events ARRAY JOIN lists AS l`, as the view `lists_of_events`.
pub(super) const LISTS: (&str, &str) = (
    "name, value, created_at, kind, pk4, id4",
    "l.name, l.value, created_at, kind, pk4, substring(id, 1, 4)",
);
const BY_TIME: (&str, &str) = (
    "kind, created_at, id8, pk4",
    "kind, created_at, toFixedString(substring(id, 1, 8), 8), toFixedString(substring(pubkey, 1, 4), 4)",
);
const BY_AUTHOR: (&str, &str) = (
    "pk8, created_at, kind, id8",
    "toFixedString(substring(pubkey, 1, 8), 8), created_at, kind, toFixedString(substring(id, 1, 8), 8)",
);

impl Rows {
    async fn of(pg: &impl GenericClient, tbl: Locator) -> Result<Rows, Error> {
        Ok(match tbl {
            Locator::ByArrival => {
                let row = derived::get(pg, tbl.as_str()).await?;
                Rows {
                    tbl,
                    epoch: last_epochs(pg).await?,
                    gone: row.map_or(0, |row| row.rolled),
                }
            }
            Locator::Lists | Locator::Ids | Locator::Tags | Locator::ByTime | Locator::ByAuthor => {
                Rows::of_chain(tbl)
            }
        })
    }

    /// Of one of the locators that hold no epoch (`LOCATORS`).
    pub(crate) fn of_chain(tbl: Locator) -> Rows {
        Rows {
            tbl,
            epoch: String::new(),
            gone: 0,
        }
    }

    /// The statement that inserts the rows of the rows of `events` that `filter` keeps: those that the chain writes for
    /// these body rows, but the epoch of `by_arrival` (`last_epochs`). `tags` holds the single-letter tags with a value,
    /// NIP-01's `[A-Za-z]`, that the row keeps at its level: of the row that wins (`FINAL`), as a lowered row beside
    /// its old one has fewer tags (docs/spec/data.md#marked-gone). The prefixes are the first bytes of the id and the
    /// pubkey. A row already there has the same key, and the two merge (`ReplacingMergeTree`).
    pub(crate) fn insert(&self, filter: &str) -> String {
        self.insert_from("events", &format!("WHERE ({filter})"))
    }

    /// `insert` of the rows of `table` that `filter` keeps, a text with its own `WHERE`. A table with the columns of the
    /// key of `events` is enough for a locator but `tags`.
    fn insert_from(&self, table: &str, filter: &str) -> String {
        let arrival = format!(
            "{}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4)",
            self.epoch
        );
        let tbl = self.tbl;
        let (columns, select) = match tbl {
            Locator::Ids => IDS,
            Locator::Lists => LISTS,
            Locator::Tags => (
                "name, value, created_at, kind, pk4, id4",
                "tag[1], tag[2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4)",
            ),
            Locator::ByTime => BY_TIME,
            Locator::ByAuthor => BY_AUTHOR,
            Locator::ByArrival => ("epoch, id8, kind, created_at, pk4", arrival.as_str()),
        };
        let joined = match tbl {
            Locator::Lists => " FINAL ARRAY JOIN lists AS l",
            Locator::Tags => " FINAL ARRAY JOIN tags AS tag",
            _ => "",
        };
        let own = match tbl {
            Locator::Lists => format!(" {PER_PARTITION}, {SMALL_BLOCKS}"),
            Locator::Tags => {
                format!(
                    " AND length(tag) >= 2 AND match(tag[1], '^[A-Za-z]$') {PER_PARTITION}, {SMALL_BLOCKS}"
                )
            }
            // The bodies of one month can have arrived in any week.
            Locator::ByArrival => format!(
                " AND insert_day > {} SETTINGS max_partitions_per_insert_block = 0",
                self.gone
            ),
            Locator::Ids | Locator::ByTime | Locator::ByAuthor => String::new(),
        };
        format!(
            "INSERT INTO {} ({columns}) SELECT {select} FROM {table}{joined} {filter}{own}",
            tbl.as_str()
        )
    }
}

/// The rows of `lists` for each body of `keys` that `events` holds, for a writer that ended after its bodies. The view
/// wrote them only if it ended too, and it sees no body that was merged since. The caller waits for the disk before
/// `of_bodies`: an id that `ids` holds is not asked for again, so its event is in every list.
pub(crate) async fn lists_of_bodies(door: &CopyDoor, keys: &[Key]) -> Result<(), Error> {
    from_events(door, Locator::Lists, keys).await
}

async fn from_events(door: &CopyDoor, tbl: Locator, keys: &[Key]) -> Result<(), Error> {
    let mut months = fallback::by_month(keys);
    while let Some(of) = months.pop() {
        let (filter, fields) = of.filter();
        if let Err(e) = send(door, tbl, "events", &filter, &fields).await {
            fallback::in_halves(&mut months, of, e)?;
        }
    }
    Ok(())
}

async fn send(
    door: &CopyDoor,
    tbl: Locator,
    table: &str,
    filter: &str,
    fields: &[String],
) -> Result<(), Error> {
    let insert = Rows::of_chain(tbl).insert_from(table, filter);
    let query = in_one_go(fallback::with_fields(door.ch().query(&insert), fields));
    let at = format!("write the {} rows of stored bodies", tbl.as_str());
    door.send(&at, query).await
}

/// The rows of the other `LOCATORS` for the bodies of `keys`, which `events` holds and whose `lists_of_bodies` are on the
/// disk: those that the chain writes for them. The key of a body gives them but its tags, which are read by key.
/// `LocatorRows` when one of the three with a row for each body lacks some afterwards: the caller then closes nothing.
pub(crate) async fn of_bodies(door: &CopyDoor, keys: &[Key]) -> Result<(), Error> {
    let ch = door.ch();
    from_events(door, Locator::Tags, keys).await?;
    for batch in keys.chunks(fallback::BATCH) {
        let (table, fields) = fallback::as_table(batch);
        for tbl in [Locator::Ids, Locator::ByTime, Locator::ByAuthor] {
            send(door, tbl, &table, "", &fields).await?;
        }
    }
    for batch in keys.chunks(fallback::BATCH) {
        let (table, fields) = fallback::as_table(batch);
        for (tbl, (columns, select)) in [
            (Locator::Ids, IDS),
            (Locator::ByTime, BY_TIME),
            (Locator::ByAuthor, BY_AUTHOR),
        ] {
            let name = tbl.as_str();
            let sql = format!(
                "SELECT count() FROM {table} WHERE ({select}) NOT IN \
                 (SELECT {columns} FROM {name} WHERE ({columns}) IN (SELECT {select} FROM {table}))"
            );
            let lacks: u64 = fallback::with_fields(ch.query(&sql), &fields)
                .fetch_one()
                .await
                .map_err(ch_error(format!("count the {name} rows of stored bodies")))?;
            if lacks > 0 {
                return Err(Error::LocatorRows { table: name, lacks });
            }
        }
    }
    Ok(())
}

/// The blocks of a statement that reads the tags of whole events: one granule of them can be 25 MB and more, and with the
/// query condition cache the engine reads no smaller block; and the blocks that it writes, as those of the statements of a
/// job (docs/spec/statistics.md#tag-blocks).
pub(super) const SMALL_BLOCKS: &str = "max_block_size = 128, use_query_condition_cache = 0, \
                            min_insert_block_size_rows = 262144, min_insert_block_size_bytes = 33554432";

/// The rows of `events` of one part of an insert: the last condition of its filter.
pub(super) const OF_PART: &str = "id BETWEEN unhex(?) AND unhex(?)";

/// Sends `insert`, a statement of `Rows` whose filter ends with `OF_PART`, for every id, and for each half of the ids of
/// a part that finds too little memory: the tags of an event have no bound but its size, so no number of rows gives one
/// for a day or a month of them. An id is a hash, so half of the ids is half of the rows. A part that failed can have
/// written some of its rows, and they are the same rows again. `bind` binds the values before those of `OF_PART`.
pub(super) async fn insert_in_parts(
    ch: &client::Client,
    ids: &Ids,
    kind: &str,
    insert: &str,
    bind: impl Fn(Query) -> Query,
    at: &str,
) -> Result<(), Error> {
    // By the first 8 bytes. The next part is the last one.
    let mut parts = vec![(0, u64::MAX)];
    while let Some((low, high)) = parts.pop() {
        let sent = bind(ids.tag(ch.query(insert), kind))
            .bind(format!("{low:016x}{}", "00".repeat(24)))
            .bind(format!("{high:016x}{}", "ff".repeat(24)))
            .execute()
            .await
            .map_err(ch_error(at));
        match sent {
            Err(error) if error.is_over_memory() && low < high => {
                let middle = low.midpoint(high);
                parts.extend([(middle + 1, high), (low, middle)]);
            }
            sent => sent?,
        }
    }
    Ok(())
}

/// The epoch of each rebuilt row of `by_arrival`, as an expression over the `insert_day` of its body: `events` does not hold the
/// number of the row, so the row gets the last acknowledged one of its insert day, of any writer. A client then reads the
/// day of its cursor and each later one again, and lacks no row. A day with no acknowledged epoch holds bodies of epochs
/// that a stop cut only, and gets the last number of all.
async fn last_epochs(pg: &impl GenericClient) -> Result<String, Error> {
    let last = batch::last_of_days(pg).await?;
    let Some(highest) = last.iter().map(|(_, epoch)| *epoch).max() else {
        return Ok("toUInt64(1)".to_owned());
    };
    let (days, epochs): (Vec<i32>, Vec<i64>) = last.into_iter().unzip();
    Ok(format!(
        "toUInt64(transform(toInt32(insert_day), {days:?}, {epochs:?}, {highest}))"
    ))
}

/// Waits until no epoch with an open number at the call can store a body any more. A writer writes the rows of
/// `by_arrival` before the bodies, so a `TRUNCATE` can take a row whose body is not in `events` yet. Once the number is
/// acknowledged, or its writer has stopped (docs/spec/data.md#writer-stopped), the body is there or never comes.
async fn bodies_landed(
    store: &Store,
    pg: &impl GenericClient,
    hooks: &mut Hooks<'_, Step>,
) -> Result<(), Error> {
    let mut open = open_epoch::list(pg).await?;
    while let Some(&(_, writer)) = open.first() {
        if store.writer_stopped(writer).await? {
            open.retain(|(_, of)| *of != writer);
            continue;
        }
        hooks.reached(|s| *s == Step::Open).await;
        tokio::time::sleep(OPEN_POLL).await;
        let now = open_epoch::list(pg).await?;
        open.retain(|number| now.contains(number));
    }
    Ok(())
}

/// A point of a rebuild where a test acts (`Hooks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The table is empty and `state` says `rebuilding`.
    Truncated,
    /// Of `by_arrival`: an epoch that was open when the table was emptied is still open, and the rebuild waits for it.
    Open,
    /// The governor gave no go-ahead; the rebuild asks again in `GO_AHEAD_POLL`.
    Waiting,
    /// Before the insert of month `n` of the list, counted from 0, once the go-ahead came.
    Month(usize),
}

/// What one run did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rebuild {
    /// The table holds the rows of every row of `events`, and `state` is `ok` again.
    Done(RebuildDoc),
    /// Another process holds the job lock `rebuild:<table>`; this run changed nothing.
    Busy,
    /// A run of the worker met the history guard; `state` stays `rebuilding`, and the next run starts again from step 1.
    HistoryGuard,
}

/// A finished rebuild: what the progress lines and the last line of docs/spec/cli.md#rebuild print.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RebuildDoc {
    pub table: String,
    /// The months of `events` read, oldest first; a test that stops the run early gets the months before the stop.
    pub months: Vec<MonthDone>,
}

/// One month read into the table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MonthDone {
    /// Its name (`partition::name`).
    pub month: String,
    pub ms: u64,
}

/// Rebuilds `tbl` from `events`: steps 1, 3, 4 and 7 of docs/spec/statistics.md#rebuild on the table itself, after a
/// `TRUNCATE`. Before each month it waits until the governor gives bulk work the go-ahead (docs/spec/cli.md#rebuild);
/// with collect stopped that is a tick under the guards of `disk_free_min`, the value of the file that collect runs with.
/// `progress` gets each month once it is in the table.
pub async fn run(
    store: &Store,
    tbl: Locator,
    disk_free_min: DiskFreeMin,
    progress: &mut (dyn FnMut(&MonthDone) + Send),
) -> Result<Rebuild, Error> {
    run_with(store, tbl, disk_free_min, progress, Hooks::default()).await
}

/// `run` of the worker, which ends at the history guard: what frees the disk is work of the same worker.
pub async fn run_by_worker(
    store: &Store,
    tbl: Locator,
    disk_free_min: DiskFreeMin,
    progress: &mut (dyn FnMut(&MonthDone) + Send),
) -> Result<Rebuild, Error> {
    let hooks = Hooks::default();
    steps(store, tbl, (disk_free_min, Full::Ends), progress, hooks).await
}

/// `run` with the hooks of a test at its `Step`s. A `Kill` returns there as a kill of the role would: the lock goes
/// with its session, `state` stays `rebuilding` and the `job` row `running`, and the next run starts again from step 1.
pub async fn run_with(
    store: &Store,
    tbl: Locator,
    disk_free_min: DiskFreeMin,
    progress: &mut (dyn FnMut(&MonthDone) + Send),
    hooks: Hooks<'_, Step>,
) -> Result<Rebuild, Error> {
    steps(store, tbl, (disk_free_min, Full::Waits), progress, hooks).await
}

async fn steps(
    store: &Store,
    tbl: Locator,
    (disk_free_min, full): (DiskFreeMin, Full),
    progress: &mut (dyn FnMut(&MonthDone) + Send),
    mut hooks: Hooks<'_, Step>,
) -> Result<Rebuild, Error> {
    open_postgres(store).await?;
    let name = job_name(tbl);
    let Some(mut lock) = Lock::take(store, &name).await? else {
        return Ok(Rebuild::Busy);
    };
    // Each queued row (maintain's, prune's, the repair's) and each running one, whose process is dead as this session
    // holds the lock. A row queued later stays queued: it asks for a rebuild that reads the record after its cause.
    let jobs = job::take(&lock.0, &name, clock::now()).await?;
    // The row of a run that stopped has the progress of that one.
    lock.built(&jobs, 0, None).await?;
    let mut doc = RebuildDoc {
        table: tbl.as_str().to_owned(),
        months: Vec::new(),
    };
    // Step 1: while `state` is `rebuilding`, a miss in the table answers "index incomplete" (docs/spec/data.md#locators).
    lock.state(store, tbl, State::Rebuilding, &[]).await?;
    lock.prove().await?;
    let since = store.disk().since();
    let ch = store.clickhouse();
    let limited = bulk::limited(ch);
    let ids = Ids::of(ch).await?;
    ch.query(&format!("TRUNCATE TABLE {} {NO_DROP_LIMIT}", tbl.as_str()))
        .execute()
        .await
        .map_err(ch_error(format!("empty {} for its rebuild", tbl.as_str())))?;
    let emptied = Some(clock::now_ms());
    lock.built(&jobs, 0, emptied).await?;
    if hooks.halted(|s| *s == Step::Truncated).await {
        return Ok(Rebuild::Done(doc));
    }
    if tbl == Locator::ByArrival {
        bodies_landed(store, &lock.0, &mut hooks).await?;
    }
    let rows = Rows::of(&lock.0, tbl).await?;
    // Step 3: the months that hold rows now. A row of `events` that lands later is in the table by the chain: a locator
    // is written after `events`, so after this `TRUNCATE`; `by_arrival` is written before, by an epoch that took its number
    // after it (`bodies_landed`).
    let months: Vec<String> = ch
        .query(
            "SELECT partition_id FROM system.parts WHERE database = currentDatabase() AND table = 'events' \
             AND active AND rows > 0 GROUP BY partition_id \
             ORDER BY multiIf(partition_id = '0', 0, partition_id = '1', 1000000, toUInt32(partition_id))",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the months of events"))?;
    // Step 4: one statement per month, every row of `events` in it, with no `insert_day` limit and no token.
    for (i, month) in months.iter().enumerate() {
        loop {
            match full.starts(governor::go_ahead(store, disk_free_min).await) {
                Some(true) => break,
                Some(false) => {
                    lock.release(&name).await?;
                    return Ok(Rebuild::HistoryGuard);
                }
                None => {
                    hooks.reached(|s| *s == Step::Waiting).await;
                    tokio::time::sleep(GO_AHEAD_POLL).await;
                }
            }
        }
        if hooks.halted(|s| *s == Step::Month(i)).await {
            return Ok(Rebuild::Done(doc));
        }
        lock.prove().await?;
        let start = Instant::now();
        let of_month = rows.insert(&format!("_partition_id = ? AND {OF_PART}"));
        let bind = |query: Query| query.bind(month);
        let at = format!(
            "rebuild {} from the events of {}",
            tbl.as_str(),
            shown(month)
        );
        insert_in_parts(&limited, &ids, "rebuild", &of_month, bind, &at).await?;
        let done = MonthDone {
            month: shown(month),
            ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        progress(&done);
        doc.months.push(done);
        lock.built(&jobs, share(i + 1, months.len()), emptied)
            .await?;
    }
    // Step 7.
    store.disk().sync(since).await?;
    lock.state(store, tbl, State::Ok, &jobs).await?;
    lock.release(&name).await?;
    Ok(Rebuild::Done(doc))
}

/// The days of a partition of `by_arrival`, counted from 1970-01-01.
const WEEK: i64 = 7;

/// Removes from `by_arrival` the weeks that ended `days` days before `now` or earlier
/// (docs/spec/data.md#arrival-window), and returns how many. The newest week that has rows stays at any age: the
/// position at the end of the data is in it, and a client that waits there missed nothing. The day goes to `derived`
/// first, so a walk that starts from now on refuses the positions that lose their rows; a run that stops after it
/// leaves rows that no walk reads, for the next one. While a rebuild of the table runs nothing goes: it writes the rows
/// after the day that it read at its start.
pub async fn trim_arrivals(store: &Store, days: u32, now: SystemTime) -> Result<u64, Error> {
    let tbl = Locator::ByArrival;
    let ch = store.clickhouse();
    let mut weeks: Vec<i64> = ch
        .query(
            "SELECT DISTINCT toInt64(partition) AS week FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active ORDER BY week",
        )
        .bind(tbl.as_str())
        .fetch_all()
        .await
        .map_err(ch_error("read the weeks of by_arrival"))?;
    let today = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 86_400;
    let first = i64::try_from(today).unwrap_or(0) - i64::from(days);
    let kept = first.div_euclid(WEEK).min(weeks.pop().unwrap_or(0));
    weeks.retain(|week| *week < kept);
    if weeks.is_empty() {
        return Ok(0);
    }
    let name = job_name(tbl);
    let Some(lock) = Lock::take(store, &name).await? else {
        return Ok(0);
    };
    let mut row = match derived::get(&lock.0, tbl.as_str()).await? {
        Some(row) => row,
        None => with_state(&lock.0, tbl, State::Ok).await?,
    };
    let gone = i32::try_from(kept * WEEK - 1).unwrap_or(i32::MAX);
    if row.rolled < gone {
        row.rolled = gone;
        copy_state(store, &row).await?;
        derived::put(&lock.0, &row).await?;
    }
    for week in &weeks {
        lock.prove().await?;
        ch.query(&format!(
            "ALTER TABLE by_arrival DROP PARTITION ID '{week}' {NO_DROP_LIMIT}"
        ))
        .execute()
        .await
        .map_err(ch_error(format!("remove the week {week} of by_arrival")))?;
    }
    lock.release(&name).await?;
    Ok(crate::count(weeks.len()))
}

/// `done` of `all` in percent: 100 with all of them only.
fn share(done: usize, all: usize) -> u8 {
    u8::try_from(done * 100 / all.max(1)).unwrap_or(100)
}

/// How much of `tbl` the rebuild that runs has written, in percent: the months done of those of the record.
pub(crate) async fn progress(pg: &impl GenericClient, tbl: Locator) -> Result<u8, Error> {
    let at = job::running_position(pg, &job_name(tbl)).await?;
    let built = at.as_ref().and_then(|at| at["progress"].as_u64());
    Ok(built.and_then(|p| u8::try_from(p).ok()).unwrap_or(0))
}

/// The time, Unix ms, up to which `by_arrival` lost rows of epochs that were not acknowledged then: the `TRUNCATE` of the
/// rebuild that runs, and `i64::MAX` before it. With no rebuild that runs, the last change of its state: the end of one, a
/// part that the engine set aside, a restore.
pub(crate) async fn emptied(pg: &impl GenericClient) -> Result<i64, Error> {
    let name = job_name(Locator::ByArrival);
    let (row, run) = tokio::try_join!(
        derived::get(pg, Locator::ByArrival.as_str()),
        job::running_position(pg, &name)
    )?;
    Ok(match run {
        Some(at) => at["emptied"].as_i64().unwrap_or(i64::MAX),
        None => row.map_or(0, |row| unix_ms(row.updated)),
    })
}

/// The job lock and the `job` rows of the rebuild of `tbl`.
pub(crate) fn job_name(tbl: Locator) -> String {
    format!("rebuild:{}", tbl.as_str())
}

/// The locators that need a whole rebuild (`run`) now, in the order of `REBUILT`: the work of a job of maintain
/// (docs/spec/code.md#maintain-jobs). A `running` row of a live rebuild counts too: `run` then answers `Busy`.
pub async fn lacking(store: &Store) -> Result<Vec<Locator>, Error> {
    store.postgres_run(Again::Always, whole).await
}

/// The locators that need a whole rebuild, in the order of `REBUILT`: the state of each is not `ok`, or its rebuild is
/// queued or was left `running`. The state alone is not enough: a rebuild that ran while the engine set a part of its
/// table aside writes `ok` at its end, and only the row that the repair queued says that the table lacks rows.
pub(super) async fn whole(pg: &impl GenericClient) -> Result<Vec<Locator>, Error> {
    let asked: Vec<String> = job::states(pg, &REBUILT.map(job_name))
        .await?
        .into_iter()
        .filter(|(_, state)| matches!(state, job::State::Queued | job::State::Running))
        .map(|(name, _)| name)
        .collect();
    let open = due(pg).await?;
    let needs = |tbl: &Locator| open.contains(tbl) || asked.contains(&job_name(*tbl));
    Ok(REBUILT.into_iter().filter(needs).collect())
}

/// The locators whose last whole rebuild has not ended, or that lost rows of any day (`lost`): `state` is not `ok`, and a
/// miss answers "index incomplete" until `run` of each has ended (docs/spec/data.md#locators).
pub(super) async fn due(pg: &impl GenericClient) -> Result<Vec<Locator>, Error> {
    let mut due = Vec::new();
    for tbl in REBUILT {
        let row = derived::get(pg, tbl.as_str()).await?;
        if row.is_some_and(|d| d.state != State::Ok) {
            due.push(tbl);
        }
    }
    Ok(due)
}

/// Marks each of `locators` `rebuilding` in the transaction `pg` of the event that took rows of any insert day: the load
/// of a backup, which holds no locator, or a part that the engine set aside. From then on only a whole rebuild gives the
/// table the rows of every stored event. Returns the rows for `copy_state`.
pub(crate) async fn lost(
    pg: &impl GenericClient,
    locators: &[Locator],
) -> Result<Vec<Derived>, Error> {
    let mut rows = Vec::new();
    for &tbl in locators {
        let row = with_state(pg, tbl, State::Rebuilding).await?;
        derived::put(pg, &row).await?;
        rows.push(row);
    }
    Ok(rows)
}

/// The tables of `derived` that no rebuild of the record gives: they hold what a pass or a day printed
/// (docs/spec/statistics.md#rebuild, "When a table is rebuilt").
const NOT_REBUILT: [&str; 2] = ["rank", "rank_runs"];

/// The statistics tables that an event of the whole record makes due (`queue_statistics`), in the order of their names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Statistics {
    /// The tables with a queued job `rebuild:<table>`.
    pub(crate) queued: Vec<String>,
    /// The names that no table of this schema has, so nothing can rebuild them.
    pub(crate) unknown: Vec<String>,
}

/// Queues the rebuild of each statistics table that `derived` names, in the transaction `pg` of the event that changed
/// the record under all of them: the load of a backup or the removal of an import run. maintain runs them
/// (docs/spec/statistics.md#rebuild). A table with a job that waits gets no second one.
pub(crate) async fn queue_statistics(
    store: &Store,
    pg: &impl GenericClient,
    args: &serde_json::Value,
) -> Result<Statistics, Error> {
    let tables: Vec<String> = store
        .clickhouse()
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'derived'",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the names of the statistics tables"))?;
    let locators = REBUILT.map(Locator::as_str);
    let (queued, unknown): (Vec<String>, Vec<String>) = derived::names(pg)
        .await?
        .into_iter()
        .filter(|tbl| !locators.contains(&tbl.as_str()) && !NOT_REBUILT.contains(&tbl.as_str()))
        .partition(|tbl| tables.contains(tbl));
    let jobs: Vec<String> = queued.iter().map(|tbl| format!("rebuild:{tbl}")).collect();
    job::queue(pg, &jobs, args).await?;
    Ok(Statistics { queued, unknown })
}

/// What an event left of a statistics table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    /// No row: the load of a backup, which holds none of these tables. The table holds no day either, so nobody takes
    /// the numbers of an empty table for those of the day of the backup.
    Nothing,
    /// Some rows: the engine set a part aside. The day stays: a rebuild copies the rows of a removed month as those up to
    /// that day (docs/spec/statistics.md#rebuild, step 5).
    Rows,
}

/// Marks each of the statistics `tables` `rebuilding` in the transaction `pg` of the event that took rows of it: until
/// its rebuild ends, no job writes a day into it, and none makes a headline or a ranking from it. Returns the rows for
/// `copy_state`. A table with no row is new: nothing reads it, and its first rebuild makes it.
pub(crate) async fn statistics_lost(
    pg: &impl GenericClient,
    tables: &[String],
    left: Left,
) -> Result<Vec<Derived>, Error> {
    let mut rows = Vec::new();
    for tbl in tables {
        let Some(mut row) = derived::get(pg, tbl).await? else {
            continue;
        };
        (row.state, row.updated) = (State::Rebuilding, clock::now());
        if left == Left::Nothing {
            (row.done_insert_day, row.oldest_map_version) = (0, None);
            row.kept_months.clear();
            row.moved_months.clear();
        }
        derived::put(pg, &row).await?;
        rows.push(row);
    }
    Ok(rows)
}

/// The `derived` row of `tbl` with `state`, now. For a locator the row holds only `state`: with no row, a first one.
async fn with_state(pg: &impl GenericClient, tbl: Locator, state: State) -> Result<Derived, Error> {
    let updated = clock::now();
    Ok(match derived::get(pg, tbl.as_str()).await? {
        Some(d) => Derived {
            state,
            updated,
            ..d
        },
        None => Derived {
            tbl: tbl.as_str().to_owned(),
            done_insert_day: 0,
            epoch: 1,
            map_version: 0,
            oldest_map_version: None,
            kept_months: Vec::new(),
            moved_months: Vec::new(),
            rolled: 0,
            state,
            updated,
        },
    })
}

/// Says that `tbl` has the rows of every stored event, when something else than a rebuild gave them.
pub(crate) async fn is_whole(
    store: &Store,
    pg: &impl GenericClient,
    tbl: Locator,
) -> Result<(), Error> {
    let row = with_state(pg, tbl, State::Ok).await?;
    derived::put(pg, &row).await?;
    copy_state(store, &row).await
}

/// The copy of `row` in `derived_state`.
pub(crate) async fn copy_state(store: &Store, row: &Derived) -> Result<(), Error> {
    let ms = row
        .updated
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    store
        .clickhouse()
        .query(
            "INSERT INTO derived_state (tbl, done_insert_day, epoch, map_version, oldest_map_version, kept_months, moved_months, state, \
               updated) \
             SELECT ?, ?, ?, ?, ?, ?, ?, ?, fromUnixTimestamp64Milli(?)",
        )
        .bind(&row.tbl)
        .bind(row.done_insert_day)
        .bind(row.epoch)
        .bind(row.map_version)
        .bind(row.oldest_map_version)
        .bind(&row.kept_months)
        .bind(&row.moved_months)
        .bind(row.state.as_str())
        .bind(ms)
        .execute()
        .await
        .map_err(ch_error(format!("write the state of {}", row.tbl)))
}

/// The partition id `id` of `events` by its name.
fn shown(id: &str) -> String {
    id.parse().map_or_else(|_| id.to_owned(), partition::name)
}

/// The job lock `rebuild:<table>` on a PostgreSQL session of its own (docs/spec/data.md#postgresql, "Job lock"):
/// `pg_try_advisory_lock(hashtext(name))`, so a second runner of the same name gets `Busy`, and a crash frees it. Its
/// name is the job's, as `doctor` reads a job lock (`hashtext(j.name)`); the keys of `pg::lock::JobLock` are fixed
/// names. The client never connects again, so an answer on it proves that the session has held the lock since the take,
/// and each statement that changes the table or its state comes after such a proof.
struct Lock(Client);

impl Lock {
    async fn take(store: &Store, name: &str) -> Result<Option<Lock>, Error> {
        let at = format!("take the job lock {name}");
        let (pg, connection) = store
            .pg_config
            .connect(tokio_postgres::NoTls)
            .await
            .map_err(pg_error(at.clone()))?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                tracing::warn!(error = %e, "connection of a rebuild lock ended");
            }
        });
        let got: bool = pg
            .query_one("SELECT pg_try_advisory_lock(hashtext($1))", &[&name])
            .await
            .map_err(pg_error(at))?
            .get(0);
        Ok(got.then_some(Lock(pg)))
    }

    async fn prove(&self) -> Result<(), Error> {
        self.0
            .query_one("SELECT 1", &[])
            .await
            .map_err(pg_error(
                "prove the rebuild lock: its session ended, so another rebuild can run; this one stopped",
            ))?;
        Ok(())
    }

    /// `progress` percent of the table is written, and it was empty at `emptied`, `None` before that: in the rows `jobs` of
    /// the run, for a reader that waits (`progress`) and one that asks for what is being stored (`emptied`).
    async fn built(&self, jobs: &[i64], progress: u8, emptied: Option<i64>) -> Result<(), Error> {
        let checkpoint = serde_json::json!({ "progress": progress, "emptied": emptied });
        for id in jobs {
            job::save(&self.0, *id, &checkpoint).await?;
        }
        Ok(())
    }

    /// `state` of the `derived` row of `tbl`: first to `derived_state` in ClickHouse, then to PostgreSQL, the
    /// authority (docs/spec/statistics.md#checkpoint), there with the end of the job rows `done`. A table whose next
    /// rebuild is queued by now stays `rebuilding`: the engine lost a part of it beside this one.
    async fn state(
        &mut self,
        store: &Store,
        tbl: Locator,
        state: State,
        done: &[i64],
    ) -> Result<(), Error> {
        let mut row = with_state(&self.0, tbl, state).await?;
        self.prove().await?;
        copy_state(store, &row).await?;
        let at = || pg_error(format!("write the state of {}", tbl.as_str()));
        let tx = self.0.transaction().await.map_err(at())?;
        // The repair after a start queues a rebuild and writes the state in one transaction: from here it waits for this one.
        let lock = "SELECT FROM derived WHERE tbl = $1 FOR UPDATE";
        tx.query_opt(lock, &[&tbl.as_str()]).await.map_err(at())?;
        let newest = job::states(&tx, &[job_name(tbl)]).await?;
        let is_asked = matches!(newest[..], [(_, job::State::Queued)]);
        if is_asked {
            row = with_state(&tx, tbl, State::Rebuilding).await?;
        }
        derived::put_with(&tx, &row, done).await?;
        tx.commit().await.map_err(at())?;
        if is_asked {
            copy_state(store, &row).await?;
        }
        Ok(())
    }

    /// Frees the lock before the session ends, so the next run of this process takes it at once. An error when this
    /// session did not hold it: then another rebuild can have run beside this one.
    async fn release(self, name: &str) -> Result<(), Error> {
        self.0
            .batch_execute(&format!(
                "DO $$ BEGIN IF NOT pg_advisory_unlock(hashtext('{name}')) THEN \
                 RAISE EXCEPTION 'this session did not hold {name}'; END IF; END $$"
            ))
            .await
            .map_err(pg_error(format!("free the job lock {name}")))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::Lock;
    use crate::testkit::TempDb;

    // Property: the lock of a rebuild is freed once: the next take gets it, and a session that lost it gives an error
    // at its release and not a clean end. Source of truth: the answer of `pg_advisory_unlock` on another session.
    #[tokio::test]
    async fn a_release_of_a_lost_lock_is_an_error() {
        const NAME: &str = "rebuild:by_time";
        let db = TempDb::new().await;
        let lock = Lock::take(db.store(), NAME).await.unwrap().unwrap();
        assert!(Lock::take(db.store(), NAME).await.unwrap().is_none());
        lock.release(NAME).await.unwrap();
        let lost = Lock::take(db.store(), NAME).await.unwrap().unwrap();
        lost.0
            .execute("SELECT pg_advisory_unlock_all()", &[])
            .await
            .unwrap();
        let error = lost.release(NAME).await.unwrap_err();
        assert!(error.to_string().contains(NAME), "{error}");
        Lock::take(db.store(), NAME).await.unwrap().unwrap();
    }
}
