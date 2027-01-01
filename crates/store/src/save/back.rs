//! Acts E and F: a month, or a whole installation, comes back from its copies. Both load the same files with the same
//! function, so what runs after each part that the engine lost is what runs when a machine died.

use std::collections::BTreeMap;

use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_core::{KindRuns, Window, clock};
use schemars::JsonSchema;
use serde::Serialize;
use tokio_postgres::Client;

use super::list::{Copy, File, List, Rows, Shelf, Stamp, What, folder, good, read, shelf};
use super::out::{counted, has_its_disk, in_tray, now, written};
use super::place::Target;
use super::rows::{self, Shape};
use super::told::{self, RestorePlan};
use super::{MOMENT, Month, lock, plan, postgres};
use crate::door::{self, NotRead};
use crate::locator::Locator;
use crate::migrations::cmd::database;
use crate::migrations::{self, Mode};
use crate::ops::{REBUILT, check_day, rebuild, repair};
use crate::partition::{self, OF_STANDING};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::{derived, installation, job, removal};
use crate::tables::{Saved, TABLES, Table, saved};
use crate::upkeep::{Turn, Waits};
use crate::writer::doubt;
use crate::{Engine, Error, Store, canon, ch_error, disk, pg_error};

/// What was removed, what was lost and what was counted stays so when an earlier night comes back: these tables are those of
/// the newest one.
const NEWEST: [&str; 6] = [
    "keep_rule",
    "removal",
    "undone_events",
    "rules_version",
    "not_read",
    "counted",
];

/// The counts of an earlier night. The copies of the counts are those of the newest one, and a number that was joined with
/// others since is there no more; but the numbers up to a day are the state of that day. So those up to the last day count, of
/// the last day that one of them ends with, and from the next day on the nights count again. What they know of the relays
/// and of the removals is what the last count of that time knew.
const COUNTED_UPTO: &str = "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, ended) \
    SELECT last + 1, arrayMax(numbers.day), map, removal, NULL, 0, numbers, fromUnixTimestamp64Milli({now:Int64}) FROM ( \
      SELECT max(c.number) AS last, max(c.day) AS newest, argMaxIf(c.map, c.number, c.day <= {last:UInt16}) AS map, \
             argMaxIf(c.removal, c.number, c.day <= {last:UInt16}) AS removal, \
             arrayFilter(n -> n.day <= {last:UInt16}, argMax(c.numbers, c.number)) AS numbers FROM counted AS c) \
    WHERE newest > {last:UInt16} AND notEmpty(numbers)";

/// With no number up to that day nothing is counted yet: a row with none would say that the days up to it were.
const NOT_COUNTED: &str =
    "DELETE FROM counted WHERE (SELECT argMax(c.day, c.number) FROM counted AS c) > {last:UInt16}";

/// The machine that made the copies can have published newer events of these addresses: turned on again, this one signs them
/// anew.
const NO_NIP66: &str = "DELETE FROM own_events WHERE publication = 'nip66'";

/// The NIP-85 events stay, as the keys that a later run deletes. The relays can have newer ones, so the next signing dates
/// each event after this time.
const NIP85_AFTER: &str = "\
WITH said AS (SELECT jsonb_build_object('after', ceil(extract(epoch FROM $1::timestamptz))::bigint) AS after),
up AS (UPDATE job SET checkpoint = coalesce(checkpoint, '{}') || said.after FROM said
       WHERE id = (SELECT max(id) FROM job WHERE name = 'nip85') RETURNING id)
INSERT INTO job (name, state, started, ended, checkpoint)
SELECT 'nip85', 'done', $1, $1, said.after FROM said WHERE NOT EXISTS (SELECT FROM up)";

fn refused(reason: String, fix: &str) -> Error {
    Error::RestoreRefused {
        reason,
        fix: fix.to_owned(),
    }
}

fn failed(detail: String) -> Error {
    Error::RestoreFailed {
        detail,
        fix: "take an earlier night: bigbrotr restore lists them".to_owned(),
    }
}

/// A night that can come back here: every file of its state was read, and is as it was written.
pub struct Restore {
    pub plan: RestorePlan,
    /// What a person wrote: each file with its name.
    pub settings: Vec<(String, Vec<u8>)>,
    /// The folder of its state.
    state_at: String,
    /// The list of the newest state.
    newest: List,
    /// Each table with the folder that it comes from.
    whole: Vec<(Rows, String)>,
    small: Vec<(Rows, String)>,
    /// Of `whole`.
    shapes: Vec<Shape>,
    /// The last epoch in the copy of the last day.
    epoch: Option<u64>,
}

impl Restore {
    /// The newest night of `installation` up to the day `to` that is not damaged, or its newest. Refused when it cannot come
    /// back into the engines of `store`. It writes nothing but the empty tables that a new machine does not have yet.
    pub async fn find(
        store: &Store,
        target: &Target,
        installation: &str,
        to: Option<Date>,
    ) -> Result<Restore, Error> {
        let pg = store.postgres();
        if recorded(store).await?.is_none() {
            migrations::migrate(store, Mode::Apply).await?;
        }
        is_empty(store, pg).await?;

        let files = target.files(installation).await?;
        let mut here = Shelf::of(installation, files.keys().map(String::as_str));
        if let Some(table) = here.unknown.first() {
            return Err(newer(target, table));
        }
        let (newest_at, newest) = good_state(target, &mut here, installation, None).await?;
        let (state, list) = match plan::night(&here, to) {
            Some(at) if at == newest_at => (at, newest.clone()),
            _ => good_state(target, &mut here, installation, to).await?,
        };
        let place = |at| folder(installation, What::State, at);
        let (state_at, newest_at) = (place(state), place(newest_at));
        let mut settings = Vec::new();
        for file in &list.settings {
            settings.push((file.name.clone(), still(target, &state_at, file).await?));
        }
        let is_newest = |rows: &Rows| NEWEST.contains(&rows.table.as_str());
        let choose = |of: fn(&List) -> &Vec<Rows>| -> Vec<(Rows, String)> {
            let old = of(&list).iter().filter(|r| !is_newest(r));
            let new = of(&newest).iter().filter(|r| is_newest(r));
            let old = old.map(|r| (r.clone(), state_at.clone()));
            old.chain(new.map(|r| (r.clone(), newest_at.clone())))
                .collect()
        };
        let whole = choose(|list| &list.clickhouse);
        let small = choose(|list| &list.postgres);

        let bytes = newest.disk_bytes.unwrap_or(0);
        let free = disk::volume(store).await?.free;
        if free < bytes {
            return Err(refused(
                format!("the record took {bytes} bytes on its disk, and this one has {free} free"),
                "use a larger disk",
            ));
        }
        let mut shapes = Vec::new();
        for (rows, _) in &whole {
            shapes.push(shape(store, target, rows).await?);
        }
        for (rows, _) in &small {
            let ours = postgres::columns(pg, &rows.table).await?;
            if let Some(column) = rows.columns.iter().find(|c| !ours.contains(c)) {
                return Err(newer(target, &format!("{}.{column}", rows.table)));
            }
        }
        let from = newest.from.unwrap_or(state.day);
        let needs = plan::needs(&here, state, from, &BTreeMap::new());
        // What the last day has, and the later rows do not come back: live goes on from there.
        let last_day = What::Day(needs.last);
        let last = needs.load.iter().find(|(what, _)| *what == last_day);
        let epoch = match last {
            Some((what, at)) => {
                let list = read(target, &folder(installation, *what, *at)).await?;
                list.and_then(|list| list.epoch)
            }
            None => None,
        };
        let loads = needs.load.iter().copied().chain([(What::State, state)]);
        let plan = told::plan(
            &here,
            &needs,
            (to, state, &list),
            &newest,
            told::bytes(installation, &files, loads),
            free,
        );
        Ok(Restore {
            plan,
            settings,
            state_at,
            newest,
            whole,
            small,
            shapes,
            epoch,
        })
    }

    /// Steps 1 and 2 of act F: fills PostgreSQL and the whole tables. A stop or a fault before its end leaves an installation
    /// that is as empty as before; from its end on, `goes_on` does the rest.
    pub async fn begin(&self, store: &Store, target: &Target) -> Result<(), Error> {
        // While they are held no role writes, and none begins.
        let mut locks = Vec::new();
        for key in [Key::BACKUP, Key::COLLECT, Key::CENSUS] {
            let name = key.name.clone();
            let Some(lock) = JobLock::take_within(store, key, MOMENT).await? else {
                let (reason, fix) = match &*name {
                    "backup" => ("a copy is being made".to_owned(), "wait for its end"),
                    role => (format!("{role} runs"), "docker compose stop collect census"),
                };
                return Err(refused(reason, fix));
            };
            locks.push(lock);
        }
        let pg = &locks[0].pg;
        is_empty(store, pg).await?;

        for ((rows, folder), table) in self.whole.iter().zip(&self.shapes) {
            run(store, &format!("TRUNCATE TABLE `{}`", table.table)).await?;
            if !load(store, target, folder, rows, table, &[]).await? {
                return Err(failed(format!("{}: {folder} is damaged", target.shown())));
            }
        }
        // The engine loaded it when it was made, before its rows were here.
        canon::load(store).await?;
        counted_up_to(store, self.plan.last).await?;
        pg.batch_execute("BEGIN")
            .await
            .map_err(pg_error("begin the load of PostgreSQL"))?;
        if let Err(e) = self.fill(store, pg, target).await {
            let _ = pg.batch_execute("ROLLBACK").await;
            return Err(e);
        }
        pg.batch_execute("COMMIT")
            .await
            .map_err(pg_error("end the load of PostgreSQL"))
    }

    /// Everything that one transaction writes: all of it is there, or nothing.
    async fn fill(&self, store: &Store, pg: &Client, target: &Target) -> Result<(), Error> {
        let at = || pg_error("fill PostgreSQL");
        let all: Vec<String> = postgres::tables().map(|t| format!("\"{t}\"")).collect();
        // With what a process that ran here wrote of these rows.
        pg.batch_execute(&format!("TRUNCATE {} CASCADE", all.join(", ")))
            .await
            .map_err(at())?;
        for table in postgres::tables() {
            if let Some((rows, folder)) = self.small.iter().find(|(rows, _)| rows.table == table) {
                postgres::load(pg, target, folder, rows).await?;
            }
        }
        for (sequence, number) in &self.newest.numbers {
            pg.execute(
                "SELECT setval(to_regclass($1), $2) WHERE to_regclass($1) IS NOT NULL",
                &[sequence, number],
            )
            .await
            .map_err(at())?;
        }
        let last = i32::try_from(self.plan.last.days()).unwrap_or(i32::MAX);
        let epoch = self.epoch.map(|e| i64::try_from(e).unwrap_or(i64::MAX));
        pg.execute(
            "DELETE FROM batch WHERE insert_day > $1 OR epoch > coalesce($2, epoch)",
            &[&last, &epoch],
        )
        .await
        .map_err(at())?;
        // What a copy brings back can have what a person removed since.
        removal::begin_again(pg, None).await?;
        pg.batch_execute(NO_NIP66).await.map_err(at())?;
        pg.execute(NIP85_AFTER, &[&clock::now()])
            .await
            .map_err(at())?;
        job::start_over(pg).await?;
        job::without_failures(pg).await?;
        let (of, has) = ((self.plan.night, self.plan.events), database(store).await?);
        installation::renew(pg, has.as_deref(), of).await?;
        rebuild::lost(pg, &REBUILT).await?;
        let cause = serde_json::json!({ "cause": "restore" });
        let statistics = rebuild::queue_statistics(store, pg, &cause).await?;
        rebuild::statistics_lost(pg, &statistics.queued, rebuild::Left::Nothing).await?;
        mark(pg, What::State, &self.state_at).await
    }
}

/// The newest state of `here` up to the day `to` whose every file is good. Those that are not are damaged in `here` from
/// then on.
async fn good_state(
    target: &Target,
    here: &mut Shelf,
    installation: &str,
    to: Option<Date>,
) -> Result<(Stamp, List), Error> {
    let mut damaged = String::new();
    while let Some((at, list)) = state(target, here, installation, to).await? {
        let place = folder(installation, What::State, at);
        let Some(bad) = first_bad(target, &place, list.files()).await? else {
            return Ok((at, list));
        };
        tracing::warn!("{}: {place}/{} is damaged", target.shown(), bad.name);
        damaged = format!("; {place}/{} is damaged", bad.name);
        here.found_damaged(What::State, at);
    }
    let up_to = to.map_or_else(String::new, |to| format!(" up to {to}"));
    Err(Error::BackupNotFound {
        detail: format!(
            "{} has no good night{up_to} of {installation}{damaged}",
            target.shown()
        ),
        fix: "bigbrotr restore lists them".to_owned(),
    })
}

/// The newest state of `here` up to the day `to` whose list can be read, with it.
async fn state(
    target: &Target,
    here: &mut Shelf,
    installation: &str,
    to: Option<Date>,
) -> Result<Option<(Stamp, List)>, Error> {
    while let Some(at) = plan::night(here, to) {
        if let Some(list) = read(target, &folder(installation, What::State, at)).await? {
            return Ok(Some((at, list)));
        }
        here.found_damaged(What::State, at);
    }
    Ok(None)
}

/// The bytes of a file that was good a moment ago.
async fn still(target: &Target, place: &str, file: &File) -> Result<Vec<u8>, Error> {
    let bytes = good(target, place, file).await?;
    bytes.map(Into::into).ok_or_else(|| {
        failed(format!(
            "{}: {place}/{} is damaged",
            target.shown(),
            file.name
        ))
    })
}

/// Refused when a restore goes on here, or a row of the work of this installation is there.
async fn is_empty(store: &Store, pg: &Client) -> Result<(), Error> {
    if begun(pg).await?.is_some() {
        return Err(refused(
            "a restore goes on here".to_owned(),
            "bigbrotr backup: it shows how far that one is",
        ));
    }
    match recorded(store).await? {
        None => Ok(()),
        Some(table) => Err(refused(
            format!(
                "this installation has rows in {table}: a restore fills an empty one, and never joins two"
            ),
            "use a new folder for its data, on this machine or on another",
        )),
    }
}

/// A table with rows that only work gives: not one of the whole tables, which `migrate` or a restore that stopped can have
/// filled, and not one that is made from the others.
async fn recorded(store: &Store) -> Result<Option<String>, Error> {
    let by_work = |t: &&Table| {
        let is_saved = matches!(t.saved, Saved::Tray | Saved::Month | Saved::Count);
        t.engine == Engine::ClickHouse && is_saved
    };
    let names: Vec<&str> = TABLES.iter().filter(by_work).map(|t| t.name).collect();
    store
        .clickhouse()
        .query(
            "SELECT table FROM system.parts \
             WHERE database = currentDatabase() AND active AND rows > 0 AND table IN ? ORDER BY table LIMIT 1",
        )
        .bind(names)
        .fetch_optional()
        .await
        .map_err(ch_error("read whether the record is empty"))
}

/// A restore that goes on.
pub(super) struct Begun {
    pub installation: String,
    pub state: Stamp,
    /// What is whole in the engines.
    pub loaded: BTreeMap<What, Stamp>,
}

/// `None`: no restore goes on.
pub(super) async fn begun(pg: &Client) -> Result<Option<Begun>, Error> {
    let rows = pg
        .query("SELECT what, copy FROM restoring", &[])
        .await
        .map_err(pg_error("read how far the restore is"))?;
    let (mut state, mut loaded) = (None, BTreeMap::new());
    for row in &rows {
        let (what, copy): (&str, &str) = (row.get(0), row.get(1));
        // Of the state the whole folder, as it names the installation.
        let (folder, at) = copy.rsplit_once('/').unwrap_or(("", copy));
        match (What::named(what), Stamp::parse(at)) {
            (Some(What::State), Some(at)) => {
                let installation = folder.split('/').next().unwrap_or_default();
                state = Some((installation.to_owned(), at));
            }
            (Some(what), Some(at)) => drop(loaded.insert(what, at)),
            _ => {
                return Err(failed(format!(
                    "the table restoring has a row that is none: {what}"
                )));
            }
        }
    }
    Ok(state.map(|(installation, state)| Begun {
        installation,
        state,
        loaded,
    }))
}

async fn mark(pg: &Client, what: What, copy: &str) -> Result<(), Error> {
    pg.execute(
        "INSERT INTO restoring (what, copy) VALUES ($1, $2)",
        &[&what.to_string(), &copy],
    )
    .await
    .map(drop)
    .map_err(pg_error("write how far the restore is"))
}

/// Steps 3 to 6 of act F; nothing when no restore goes on. A copy that is whole in the engines is never loaded again.
pub(super) async fn goes_on(store: &Store, target: &Target) -> Result<Turn, Error> {
    let Some(lock) = lock(store).await? else {
        return Ok(Turn::Waits(Waits::Other));
    };
    let pg = &lock.pg;
    let Some(Begun {
        installation,
        state,
        mut loaded,
    }) = begun(pg).await?
    else {
        return Ok(Turn::Done);
    };
    if !has_its_disk(store).await? {
        return Err(refused(
            "ClickHouse is not on the disk on which this restore began".to_owned(),
            "mount that disk\nbigbrotr init --restore <target>: it begins again, in a new folder",
        ));
    }
    let installation = installation.as_str();
    let mut here = shelf(target, installation, None).await?;
    let Some((_, newest)) = self::state(target, &mut here, installation, None).await? else {
        return Err(Error::BackupFailed {
            detail: format!("{} has nothing of {installation} any more", target.shown()),
            fix: "mount the disk of the backups again".to_owned(),
        });
    };
    let from = newest.from.unwrap_or(state.day);
    let needs = loop {
        let needs = plan::needs(&here, state, from, &loaded);
        let Some(&(what, at)) = needs.load.first() else {
            break needs;
        };
        let since = store.disk().since();
        if one(store, target, installation, (what, at), &here, needs.last).await? {
            store.disk().sync(since).await?;
            mark(pg, what, &at.to_string()).await?;
            loaded.insert(what, at);
        } else {
            // Another one of it can be good.
            here.found_damaged(what, at);
        }
    };
    let days = needs.lost(&written(pg, None).await?);
    // A later day can have copies of the events of a lost one, of any month.
    let months = match days.is_empty() {
        true => Vec::new(),
        false => partition::held(store, "copy_changes").await?,
    };
    let lost: Vec<NotRead> = days.into_iter().map(day_not_read).collect();
    door::events_lost(store, &months, &lost).await?;
    for what in plan::gone(&here, &newest.months, &loaded) {
        if let What::Month(month) = what {
            month
                .is_lost(store, clock::now_ms(), "copy damaged")
                .await?;
        }
    }
    match removals(store).await? {
        Turn::Done => {}
        waits => return Ok(waits),
    }
    // A copy of a month has what came before its day, and no writer brought here what came in today.
    let today = now(store).await?.day;
    for table in door::OF_TRAY {
        door::fill(store, table, today, today).await?;
    }
    check_day::fill(store.clickhouse(), clock::now()).await?;
    // Each insert into `events` wrote its rows of the lists. The others are made by the worker, after this.
    rebuild::is_whole(store, pg, Locator::Lists).await?;
    for table in derived::names(pg).await? {
        if let Some(row) = derived::get(pg, &table).await? {
            rebuild::copy_state(store, &row).await?;
        }
    }
    doubt::merge_restored(store).await?;
    let came = store.job_query("SELECT count() FROM events FINAL", "save.came")?;
    let came = came.fetch_one::<u64>().await;
    installation::came(pg, came.map_err(ch_error("count what came back"))?).await?;
    pg.execute("DELETE FROM restoring", &[])
        .await
        .map_err(pg_error("end the restore"))?;
    Ok(Turn::Done)
}

/// Loads one copy, with no row of a day after `last`. `false`: it has a damaged file, and `here` did not know that. What is
/// good of a month of which every copy is damaged comes back, and the rest is told.
async fn one(
    store: &Store,
    target: &Target,
    installation: &str,
    (what, at): (What, Stamp),
    here: &Shelf,
    last: Date,
) -> Result<bool, Error> {
    let place = folder(installation, what, at);
    if let What::Day(_) = what
        && !is_good(target, &place).await?
    {
        // Nothing of it: what is left would say of a copy that is gone that it was read.
        return Ok(false);
    }
    empty(store, what).await?;
    if matches!(what, What::Day(day) if day == at.day) {
        return open_day(store, target, &place, last).await;
    }
    if load_copy(store, target, &place, None, Some(last)).await? {
        return Ok(true);
    }
    if !here.is_damaged(what, at) {
        return Ok(false);
    }
    if let What::Month(month) = what {
        month
            .is_lost(store, clock::now_ms(), "copy damaged")
            .await?;
    }
    Ok(true)
}

/// Acts A and B until no removal is open.
async fn removals(store: &Store) -> Result<Turn, Error> {
    loop {
        match door::go_on(store).await? {
            Turn::More => {}
            turn => return Ok(turn),
        }
    }
}

/// What came of a month of which the engine lost a part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mended {
    /// Every row that it had is there.
    Whole,
    /// It has what the copies and the tray had. The rest is in the part that the engine set aside, if anywhere.
    InPart,
    Waits(Waits),
}

/// Act E: the engine lost a part of `month`. What is left of it in the tray and at the target comes back, and what was read
/// of its time is read again when that is not all. The word for it is the last step: a reading that ends before it can still
/// have called an event known that was lost.
pub(super) async fn mend(
    store: &Store,
    target: Option<&Target>,
    month: Month,
) -> Result<Mended, Error> {
    let Some(lock) = lock(store).await? else {
        return Ok(Mended::Waits(Waits::Other));
    };
    let pg = &lock.pg;
    let own = What::Month(month);
    if let Some(table) = month.table.strip_prefix("tray_") {
        // An epoch of the day before can have written some of its rows after midnight.
        let day = Date::from_days(month.partition.into());
        door::fill(store, table, day.days_ago(1), day).await?;
        return Ok(match repair::lost_tables(store).await?.contains(table) {
            true => Mended::InPart,
            false => Mended::Whole,
        });
    }
    if own.is_of_tray() {
        from_tray(store, month).await?;
    }
    let mut loaded = BTreeMap::new();
    if let Some(target) = target {
        let installation = installation::id(pg).await?;
        let mut here = shelf(target, &installation, None).await?;
        loaded = loop {
            match load_month(store, target, &installation, &here, month).await? {
                Loaded::Good(copies) => break copies,
                Loaded::Damaged(what, at) => here.found_damaged(what, at),
            }
        };
    }
    if own.is_of_tray() {
        // Of today a copy can have what the tray lost too.
        let today = now(store).await?.day;
        door::fill(store, month.table, today, today).await?;
        door::begin_again(store, None).await?;
    }
    let is_whole = is_whole(store, pg, month, &loaded).await?;
    // A word for each table: two losses with the same one are one row, and the end of the copies is none of the events.
    let why = match month.table {
        "events" => "events lost",
        _ => "copies lost",
    };
    match (month.table, is_whole) {
        (_, false) => month.is_lost(store, door::COLLECT_STARTS, why).await?,
        // Each event that a reading called known meanwhile is there again.
        ("events", true) => {}
        // What a reading did not find any more meanwhile was compared with too few copies.
        (_, true) => month.is_lost(store, clock::now_ms(), why).await?,
    }
    Ok(match is_whole {
        true => Mended::Whole,
        false => Mended::InPart,
    })
}

/// Whether the good copies `loaded` and the tray had every row that `month` had.
async fn is_whole(
    store: &Store,
    pg: &Client,
    month: Month,
    loaded: &BTreeMap<What, Stamp>,
) -> Result<bool, Error> {
    let own = What::Month(month);
    let its = loaded.get(&own).map(|at| at.day);
    if own.is_of_tray() {
        let lost = repair::lost_tables(store).await?;
        let tray = match lost.contains(&format!("tray_{}", month.table)) {
            true => Vec::new(),
            false => in_tray(store).await?,
        };
        let has = |day: &Date| loaded.contains_key(&What::Day(*day)) || tray.contains(day);
        let since = its.unwrap_or(Date::from_days(0));
        return Ok(written(pg, None).await?.range(since..).all(has));
    }
    if saved(Saved::Count).any(|t| t.name == month.table) {
        let counts = counted(store).await?;
        return Ok(counts.iter().all(|count| loaded.contains_key(count)));
    }
    // Once the month was over no row came to it, so its copy has them all.
    let end = Partition::new(month.partition).map(|month| *month.seconds().end());
    Ok(its
        .zip(end)
        .is_some_and(|(its, end)| its.days().unsigned_abs() * 86_400 > end))
}

/// What came of the copies of a month.
enum Loaded {
    /// Each has its rows in the engine. Of these every file was good.
    Good(BTreeMap<What, Stamp>),
    /// Nobody knew that this one is damaged: then another one of it can be good.
    Damaged(What, Stamp),
}

/// Loads the rows of `month` from every copy that has some: its own and, with a tray, those of the days since; of a result
/// that of each count.
async fn load_month(
    store: &Store,
    target: &Target,
    installation: &str,
    here: &Shelf,
    month: Month,
) -> Result<Loaded, Error> {
    let own = What::Month(month);
    let is_result = saved(Saved::Count).any(|t| t.name == month.table);
    let its = here.best(own);
    let copies = here.all().filter_map(|what| {
        let at = match what {
            What::Day(day) if own.is_of_tray() && its.is_none_or(|at| day >= at.day) => {
                here.best(what)
            }
            What::Count(_) if is_result => here.best(what),
            _ if what == own => its,
            _ => None,
        };
        Some((what, at?))
    });
    let (mut good, shape) = (BTreeMap::new(), Shape::of(store, month.table).await?);
    for (what, at) in copies {
        let place = folder(installation, what, at);
        // Nothing leaves the engine for a copy that nobody has read.
        if shape.joins || is_good(target, &place).await? {
            let last = make_room(store, &shape, month.partition, (what, at)).await?;
            if load_copy(store, target, &place, Some(month), last).await? {
                good.insert(what, at);
                continue;
            }
        }
        if !here.is_damaged(what, at) {
            return Ok(Loaded::Damaged(what, at));
        }
    }
    Ok(Loaded::Good(good))
}

/// Writes the rows of the month that the tray has into its table.
async fn from_tray(store: &Store, month: Month) -> Result<(), Error> {
    let Month { table, partition } = month;
    let (into, tray) = (
        Shape::of(store, table).await?,
        Shape::of(store, &format!("tray_{table}")).await?,
    );
    let columns = rows::quoted(&tray.shared_with(&into));
    let sql = format!(
        "INSERT INTO `{table}` ({columns}) SELECT {columns} FROM `tray_{table}` WHERE ({}) = {partition}",
        into.partition
    );
    let done = store.job_query(&sql, "save.tray")?.execute().await;
    done.map_err(ch_error("write the rows of the tray again"))
}

/// Deletes the rows of `partition` that the copy of `what` at `at` has, where the same row twice would count twice. Returns the
/// last day of which the copy is then to load: what came on the day of the copy can be there and not in it.
async fn make_room(
    store: &Store,
    shape: &Shape,
    partition: u32,
    (what, at): (What, Stamp),
) -> Result<Option<Date>, Error> {
    if shape.joins {
        return Ok(None);
    }
    let (rows, last) = match (what, &shape.insert_day) {
        (What::Count(number), _) => (format!("number = {number}"), None),
        (_, Some(day)) => (
            format!("{day} < {}", at.day.days()),
            Some(at.day.days_ago(1)),
        ),
        (_, None) => ("true".to_owned(), None),
    };
    let table = &shape.table;
    let sql = format!("DELETE FROM `{table}` WHERE _partition_id = '{partition}' AND {rows}");
    run(store, &sql).await?;
    Ok(last)
}

/// Loads a copy: of its rows only those of the month `only`, and only those up to the day `last`. `false`: some of its files
/// are damaged, and the rest is loaded. Rows of the record that are there already join with theirs.
async fn load_copy(
    store: &Store,
    target: &Target,
    place: &str,
    only: Option<Month>,
    last: Option<Date>,
) -> Result<bool, Error> {
    let Some(list) = read(target, place).await? else {
        return Ok(false);
    };
    let of = |rows: &&Rows| only.is_none_or(|month| month.table == rows.table);
    let mut whole = true;
    // The events before their copies, and these before the readings that say so.
    for rows in list.clickhouse.iter().rev().filter(of) {
        let table = shape(store, target, rows).await?;
        let month = only.map(|month| format!("({}) = {}", table.partition, month.partition));
        let day = table.insert_day.as_ref().zip(last);
        let day = day.map(|(day, last)| format!("{day} <= {}", last.days()));
        let keep: Vec<String> = month.into_iter().chain(day).collect();
        whole &= load(store, target, place, rows, &table, &keep).await?;
    }
    Ok(whole)
}

/// Loads a day that went on while it was saved. Its events were read after their copies, so some are there without one: no
/// relay would have given them. They stay out, as no reading of the copy says that they were read.
async fn open_day(store: &Store, target: &Target, place: &str, last: Date) -> Result<bool, Error> {
    /// The events that one statement compares with the copies: its memory has a bound, and the day has none.
    const AT_ONCE: u64 = 200_000;
    let Some(list) = read(target, place).await? else {
        return Ok(false);
    };
    for rows in &list.clickhouse {
        let table = shape(store, target, rows).await?;
        let day = table.insert_day.as_ref();
        let keep: Vec<String> = day
            .map(|day| format!("{day} <= {}", last.days()))
            .into_iter()
            .collect();
        if rows.table != "events" {
            if !load(store, target, place, rows, &table, &keep).await? {
                return Ok(false);
            }
            continue;
        }
        // The tray of this machine is empty: nothing is written until the restore has ended.
        let tray = Shape::of(store, "tray_events").await?;
        run(store, "TRUNCATE TABLE tray_events").await?;
        if !load(store, target, place, rows, &tray, &keep).await? {
            return Ok(false);
        }
        let parts = rows.rows.div_ceil(AT_ONCE).max(1);
        let columns = rows::quoted(&tray.shared_with(&table));
        for part in 0..parts {
            let these = format!("FROM tray_events WHERE cityHash64(id) % {parts} = {part}");
            let sql = format!(
                "INSERT INTO events ({columns}) SELECT {columns} {these} AND (created_at, id) IN ( \
                   SELECT created_at, id FROM copy_changes \
                   WHERE (created_at, id) IN (SELECT created_at, id {these})) SETTINGS {}",
                rows::LOAD
            );
            let done = store.job_query(&sql, "save.tray")?.execute().await;
            done.map_err(ch_error("write the events of the last day"))?;
        }
        run(store, "TRUNCATE TABLE tray_events").await?;
    }
    Ok(true)
}

/// Whether every file of the copy is good.
async fn is_good(target: &Target, place: &str) -> Result<bool, Error> {
    let Some(list) = read(target, place).await? else {
        return Ok(false);
    };
    let bad = first_bad(target, place, list.files()).await?;
    if let Some(bad) = bad {
        tracing::warn!("{}: {place}/{} is damaged", target.shown(), bad.name);
    }
    Ok(bad.is_none())
}

/// Takes out what a stop left of a copy whose rows do not join with themselves.
async fn empty(store: &Store, what: What) -> Result<(), Error> {
    match what {
        What::Month(Month { table, partition }) if !Shape::of(store, table).await?.joins => {
            let sql = format!("ALTER TABLE `{table}` DROP PARTITION ID '{partition}'");
            run(store, &sql).await
        }
        What::Count(number) => {
            for table in saved(Saved::Count) {
                let rows = format!("FROM `{}` WHERE number = {number}", table.name);
                let any: u64 = store
                    .clickhouse()
                    .query(&format!("SELECT count() FROM (SELECT 1 {rows} LIMIT 1)"))
                    .fetch_one()
                    .await
                    .map_err(ch_error("look for rows of a count"))?;
                // A delete writes each part anew, and nearly always there is nothing.
                if any > 0 {
                    run(store, &format!("DELETE {rows}")).await?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Loads the files of `rows` that are good. `false`: one was not.
async fn load(
    store: &Store,
    target: &Target,
    place: &str,
    rows: &Rows,
    table: &Shape,
    keep: &[String],
) -> Result<bool, Error> {
    let mut whole = true;
    for file in &rows.files {
        match good(target, place, file).await? {
            Some(bytes) => rows::load(store, table, &rows.columns, keep, bytes).await?,
            None => {
                tracing::warn!("{}: {place}/{} is damaged", target.shown(), file.name);
                whole = false;
            }
        }
    }
    Ok(whole)
}

async fn first_bad<'f>(
    target: &Target,
    place: &str,
    files: impl Iterator<Item = &'f File>,
) -> Result<Option<&'f File>, Error> {
    for file in files {
        if good(target, place, file).await?.is_none() {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// The form of the table of `rows`. Refused when it lacks one of their columns, or is none of ours.
async fn shape(store: &Store, target: &Target, rows: &Rows) -> Result<Shape, Error> {
    let ours = |t: &Table| {
        t.engine == Engine::ClickHouse && t.saved != Saved::Again && t.name == rows.table
    };
    if !TABLES.iter().any(ours) {
        return Err(newer(target, &rows.table));
    }
    let table = Shape::of(store, &rows.table).await?;
    match table.unknown(rows).first() {
        Some(column) => Err(newer(target, &format!("{}.{column}", rows.table))),
        None => Ok(table),
    }
}

fn newer(target: &Target, what: &str) -> Error {
    refused(
        format!(
            "{} has {what}, which this version of BigBrotr does not know",
            target.shown()
        ),
        "use the version that saved it, or a newer one",
    )
}

async fn run(store: &Store, sql: &str) -> Result<(), Error> {
    let sent = store
        .clickhouse()
        .query(sql)
        .with_setting("max_partition_size_to_drop", "0")
        .with_setting("max_table_size_to_drop", "0");
    sent.execute().await.map_err(ch_error("empty a table"))
}

/// Puts the counts at the end of the day `last`.
async fn counted_up_to(store: &Store, last: Date) -> Result<(), Error> {
    for sql in [COUNTED_UPTO, NOT_COUNTED] {
        let sent = store.clickhouse().query(sql).param("last", last.days());
        let sent = sent.param("now", clock::now_ms());
        let at = ch_error("put the counts at their day");
        sent.execute().await.map_err(at)?;
    }
    Ok(())
}

impl Month {
    /// Writes that it lost rows: no reading that ended before `to_ms` says anything any more of its time and kinds. Nothing for
    /// a table whose rows say nothing of an event.
    async fn is_lost(self, store: &Store, to_ms: i64, why: &'static str) -> Result<(), Error> {
        // A reading that is lost claims nothing.
        if !self.is_of_tray() || self.table == "readings" {
            return Ok(());
        }
        let Some((created, kinds)) = self.of_events() else {
            return Ok(());
        };
        let lost = NotRead {
            created,
            kinds,
            ended_ms: (0, to_ms),
            why,
        };
        let lone: &[u32] = match self.table {
            "events" => &[self.partition],
            _ => &[],
        };
        door::events_lost(store, lone, &[lost]).await
    }

    /// The time and the kinds of the events of its partition.
    fn of_events(self) -> Option<(Window, KindRuns)> {
        let standing: KindRuns = STANDING.into_iter().collect();
        if self.partition == OF_STANDING {
            return Some((ALL_TIME, standing));
        }
        let month = Partition::new(self.partition)?;
        let seconds = month.seconds();
        let time = Window {
            t_from: *seconds.start(),
            t_to: seconds.end().saturating_add(1),
        };
        Some((time, KindRuns::all().without(&standing)))
    }
}

const ALL_TIME: Window = Window {
    t_from: 0,
    t_to: u64::MAX,
};

/// What the readings said from `day` on, whose rows are lost: a later one called the events known that came on it.
fn day_not_read(day: Date) -> NotRead {
    NotRead {
        created: ALL_TIME,
        kinds: KindRuns::all(),
        ended_ms: (day.start_ms(), clock::now_ms()),
        why: "copy damaged",
    }
}

/// What `backup check` found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Checked {
    /// The copies that were read.
    pub copies: u64,
    /// Their files.
    pub files: u64,
    /// The bytes of these files.
    pub bytes: u64,
    /// The files that are not what their list says. Their copies are made anew in the next night.
    pub damaged: Vec<String>,
}

/// Reads every file of this installation at the target, and compares it with its list.
pub async fn check(store: &Store, target: &Target) -> Result<Checked, Error> {
    let installation = installation::id(store.postgres()).await?;
    let here: Shelf = shelf(target, &installation, None).await?;
    let mut all = Checked::default();
    for (what, at, _) in here.copies().filter(|(.., copy)| *copy == Copy::Whole) {
        let place = folder(&installation, what, at);
        // It went meanwhile: a newer one took its place.
        let Some(list) = read(target, &place).await? else {
            continue;
        };
        let before = all.damaged.len();
        for file in list.files() {
            if good(target, &place, file).await?.is_none() {
                all.damaged.push(format!("{place}/{}", file.name));
            }
            all.files += 1;
            all.bytes += file.bytes;
        }
        all.copies += 1;
        if all.damaged.len() > before && read(target, &place).await?.is_some() {
            super::list::mark_damaged(target, &place).await?;
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests;
