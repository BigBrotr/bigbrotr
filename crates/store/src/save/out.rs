//! Act D: what is saved each night, read from the engines and written to the target. A copy counts once its list is there,
//! which is its last file; then, and not before, what it replaces goes. So a stop at any place costs the copy in hand.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bigbrotr_core::time::Date;
use tokio::time::Instant;

use super::list::{Copy, Draft, FORM, List, Shelf, Stamp, What, folder, forget, shelf};
use super::place::Target;
use super::rows::{self, Shape, Stretch, Which};
use super::{Month, lock, plan, postgres, told};
use crate::migrations::cmd::database;
use crate::ops::repair;
use crate::pg::rows::installation;
use crate::tables::{Saved, Table, saved};
use crate::upkeep::{Turn, Waits};
use crate::{Engine, Error, Store, ch_error, pg_error};

/// What each act reads and writes at the target.
struct Saver<'a> {
    store: &'a Store,
    target: &'a Target,
    installation: String,
}

/// The months and the counts that the record has, each with the time of its last change; a join of parts counts as one.
pub(super) type Stored = BTreeMap<What, Stamp>;

fn failed(detail: String, fix: &str) -> Error {
    Error::BackupFailed {
        detail,
        fix: fix.to_owned(),
    }
}

fn refused(reason: String, fix: &str) -> Error {
    Error::BackupRefused {
        reason,
        fix: fix.to_owned(),
    }
}

fn clickhouse(how: Saved) -> impl Iterator<Item = &'static Table> {
    saved(how).filter(|t| t.engine == Engine::ClickHouse)
}

impl<'a> Saver<'a> {
    /// Refused at a target that lacks the last state of this installation: a disk that is not mounted looks like an empty
    /// target, and all would go to the disk below it. And when that state is of a time that is not here yet: either the clock
    /// was wrong then, or it is now, and the new copies would lack what came in between. And while the record lacks what it
    /// had: a disk, or a part that is not mended yet. What is left would take the place of the copies that have it.
    async fn open(store: &'a Store, target: &'a Target) -> Result<Saver<'a>, Error> {
        on_its_disk(store).await?;
        if let Some(month) = repair::lost_months(store).await?.first() {
            return Err(refused(
                format!(
                    "ClickHouse lost a part of {}, and maintain mends it before it is saved again",
                    What::Month(*month)
                ),
                "docker compose logs maintain: why it is not mended yet",
            ));
        }
        let installation = installation::id(store.postgres()).await?;
        let last = installation::saved_at(store.postgres())
            .await?
            .map(Stamp::of);
        if let Some(last) = last
            && last > now(store).await?
        {
            return Err(failed(
                format!(
                    "the last backup is of {last}, which is later than the clock of this machine"
                ),
                "look at the clock: date -u; when it is right: bigbrotr backup now --all",
            ));
        }
        let last = last.map(|at| at.to_string());
        let states = match &last {
            Some(_) => {
                target
                    .names(&format!("{installation}/{}", What::State))
                    .await?
            }
            None => Vec::new(),
        };
        if let Some(last) = last
            && !states.contains(&last)
        {
            return Err(failed(
                format!(
                    "{} is not the target of yesterday: the copies of {last} are not there",
                    target.shown()
                ),
                "mount the disk of the backups; for a new target: bigbrotr backup now --all",
            ));
        }
        Ok(Saver {
            store,
            target,
            installation,
        })
    }

    async fn draft(&self, what: What, at: Stamp) -> Result<Draft<'a>, Error> {
        Draft::begin(self.target, folder(&self.installation, what, at)).await
    }

    async fn shelf(&self, what: Option<What>) -> Result<Shelf, Error> {
        let now = now(self.store).await?;
        let here = shelf(self.target, &self.installation, what).await?;
        Ok(here.seen_at(now))
    }

    async fn forget(&self, copies: Vec<(What, Stamp)>) -> Result<(), Error> {
        for (what, at) in copies {
            forget(self.target, &folder(&self.installation, what, at)).await?;
        }
        Ok(())
    }

    /// Saves a month or a count anew, and then its older copies go.
    async fn anew(&self, what: What) -> Result<(), Error> {
        let at = now(self.store).await?;
        let tables: Vec<(&'static str, Which)> = match what {
            What::Month(month) => {
                self.room(month).await?;
                let Month { table, partition } = month;
                let yesterday = at.day.days_ago(1);
                let which = if what.is_of_tray() {
                    no_undo(self.store).await?;
                    // Else it has one half of an epoch, and no copy of a day before it has the other.
                    written_out(self.store.postgres(), yesterday).await?;
                    Which::Before(partition, at.day.days())
                } else {
                    Which::Partition(partition)
                };
                vec![(table, which)]
            }
            What::Count(number) => clickhouse(Saved::Count)
                .map(|t| (t.name, Which::Count(number)))
                .collect(),
            What::State | What::Day(_) => return Ok(()),
        };
        let draft = self.draft(what, at).await?;
        let mut list = List {
            form: FORM,
            ..List::default()
        };
        for (table, which) in tables {
            let table = Shape::of(self.store, table).await?;
            let (from, into) = (&table, &table);
            list.clickhouse
                .push(rows::save(self.store, &draft, Stretch { from, into, which }).await?);
        }
        if matches!(what, What::Count(_)) && !counted(self.store).await?.contains(&what) {
            return Err(replaced());
        }
        if what.is_of_tray() {
            no_undo(self.store).await?;
        }
        draft.end(&list).await?;
        let here = self.shelf(Some(what)).await?;
        self.forget(plan::goes(&here, &BTreeSet::from([what]), at, None))
            .await
    }

    /// Asked before the first file: a month that stops half way is a copy that does not count, and its room is gone.
    async fn room(&self, month: Month) -> Result<(), Error> {
        let Some(free) = self.target.free()? else {
            return Ok(());
        };
        let bytes: u64 = self
            .store
            .clickhouse()
            .query(
                "SELECT sum(bytes_on_disk) FROM system.parts \
                 WHERE database = currentDatabase() AND active AND table = ? AND partition_id = ?",
            )
            .bind(month.table)
            .bind(month.partition.to_string())
            .fetch_one()
            .await
            .map_err(ch_error("read the size of a month"))?;
        if free >= bytes {
            return Ok(());
        }
        Err(failed(
            format!(
                "{} has {free} free bytes, and {} needs {bytes}",
                self.target.shown(),
                What::Month(month)
            ),
            "make room there",
        ))
    }
}

pub(super) async fn now(store: &Store) -> Result<Stamp, Error> {
    let now: u32 = store
        .clickhouse()
        .query("SELECT toUnixTimestamp(now())")
        .fetch_one()
        .await
        .map_err(ch_error("read the time"))?;
    Ok(Stamp::of_unix(now))
}

/// The time in the first second after `before`, which is over in less than one.
async fn after(store: &Store, before: Stamp) -> Result<Stamp, Error> {
    for _ in 0..20 {
        let at = now(store).await?;
        if at > before {
            return Ok(at);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(failed(
        format!("the clock of ClickHouse went back behind {before}"),
        "date -u: is the clock of this machine right",
    ))
}

/// The months of the tables that are saved by month, and the counts that count.
pub(super) async fn stored(store: &Store) -> Result<Stored, Error> {
    let ch = store.clickhouse();
    let tables: Vec<&'static str> = clickhouse(Saved::Tray)
        .chain(clickhouse(Saved::Month))
        .map(|t| t.name)
        .collect();
    let rows: Vec<(String, u32, u32)> = ch
        .query(
            "SELECT table, toUInt32(partition_id), max(toUnixTimestamp(modification_time)) FROM system.parts \
             WHERE database = currentDatabase() AND active AND rows > 0 AND table IN ? GROUP BY table, partition_id",
        )
        .bind(&tables)
        .fetch_all()
        .await
        .map_err(ch_error("read the months of the record"))?;
    let months = rows.into_iter().filter_map(|(table, partition, changed)| {
        let table = tables.iter().find(|t| **t == table)?;
        Some((
            What::Month(Month { table, partition }),
            Stamp::of_unix(changed),
        ))
    });
    // Written before `counted` named it, and never changed after.
    let counts = counted(store).await?;
    let counts = counts.into_iter().map(|what| (what, Stamp::of_unix(0)));
    Ok(months.chain(counts).collect())
}

/// The counts that count now.
pub(super) async fn counted(store: &Store) -> Result<BTreeSet<What>, Error> {
    let numbers: Vec<u32> = store
        .clickhouse()
        .query("SELECT number FROM counted_now")
        .fetch_all()
        .await
        .map_err(ch_error("read the counts that count"))?;
    Ok(numbers.into_iter().map(What::Count).collect())
}

/// An error while an import is undone: the copies of its events are gone and the events are not, and a month that is saved
/// now would bring these back for ninety nights, with nothing that names them.
async fn no_undo(store: &Store) -> Result<(), Error> {
    match is_undoing(store).await? {
        false => Ok(()),
        true => Err(failed(
            "an import is undone, and its events go at the next start of collect".to_owned(),
            "start collect again, and ask again",
        )),
    }
}

async fn is_undoing(store: &Store) -> Result<bool, Error> {
    let sql = "SELECT count() FROM undone_events";
    let listed = store.clickhouse().query(sql).fetch_one::<u64>().await;
    Ok(listed.map_err(ch_error("read the import that is undone"))? > 0)
}

/// The next count deletes the rows of each number that the last one joined with others: so they were all there for as long as
/// the number counts.
fn replaced() -> Error {
    failed(
        "a count ended while the results were read".to_owned(),
        "ask again",
    )
}

pub(super) async fn day(store: &Store, target: &Target, day: Date) -> Result<Turn, Error> {
    let Some(lock) = lock(store).await? else {
        return Ok(Turn::Waits(Waits::Other));
    };
    let saver = Saver::open(store, target).await?;
    let (what, at) = (What::Day(day), now(store).await?);
    let here = saver.shelf(Some(what)).await?;
    // A day that stayed, as a removal needed it, is saved anew when that took rows of it.
    let changed = changed(store, day).await?;
    let is_over = |at: Stamp, copy| copy == Copy::Whole && at.day > day && at > changed;
    if here.newest(what, is_over).is_none() {
        // Read first: the rows of these epochs are all in the tray.
        let epoch: i64 = lock
            .pg
            .query_one(
                "SELECT coalesce((SELECT min(epoch) - 1 FROM open_epoch), (SELECT max(epoch) FROM batch), 0)",
                &[],
            )
            .await
            .map_err(pg_error("read the last epoch that is written"))?
            .get(0);
        let draft = saver.draft(what, at).await?;
        let mut list = List {
            form: FORM,
            epoch: u64::try_from(epoch).ok(),
            ..List::default()
        };
        // A reading has its copies and a copy its event, also on the day of today, when the writers go on: what was being
        // written when a table was read is whole before the next one is.
        let tables: Vec<&Table> = clickhouse(Saved::Tray).collect();
        for table in tables.into_iter().rev() {
            written_out(&lock.pg, day).await?;
            let from = Shape::of(store, &tray(table)).await?;
            let into = Shape::of(store, table.name).await?;
            let stretch = Stretch {
                from: &from,
                into: &into,
                which: Which::Day(day.days()),
            };
            list.clickhouse
                .push(rows::save(store, &draft, stretch).await?);
        }
        draft.end(&list).await?;
    }
    Ok(Turn::Done)
}

/// When the last part of `day` was written in the tray, also by a merge or a delete.
async fn changed(store: &Store, day: Date) -> Result<Stamp, Error> {
    let trays: Vec<String> = clickhouse(Saved::Tray).map(tray).collect();
    let at: u32 = store
        .clickhouse()
        .query(
            "SELECT max(toUnixTimestamp(modification_time)) FROM system.parts \
             WHERE database = currentDatabase() AND active AND table IN ? AND partition_id = ?",
        )
        .bind(&trays)
        .bind(day.days().to_string())
        .fetch_one()
        .await
        .map_err(ch_error("read when a day of the tray changed"))?;
    Ok(Stamp::of_unix(at))
}

fn tray(table: &Table) -> String {
    format!("tray_{}", table.name)
}

/// Waits until every epoch and block that is open now, and was on `day`, has written all its rows.
async fn written_out(pg: &tokio_postgres::Client, day: Date) -> Result<(), Error> {
    /// A block of an import takes some seconds (start values).
    const MOST: Duration = Duration::from_secs(60);
    const LOOK: Duration = Duration::from_millis(200);
    let at = || pg_error("read the epochs that are open");
    let last = pg
        .query_one(
            "SELECT coalesce(max(epoch), 0) FROM open_epoch WHERE epoch < $1",
            &[&(day.start_ms() + 86_400_000)],
        )
        .await
        .map_err(at())?;
    let (last, began): (i64, _) = (last.get(0), Instant::now());
    loop {
        let open = pg
            .query_one(
                "SELECT EXISTS (SELECT FROM open_epoch WHERE epoch <= $1)",
                &[&last],
            )
            .await
            .map_err(at())?;
        if !open.get::<_, bool>(0) {
            return Ok(());
        }
        if began.elapsed() > MOST {
            return Err(failed(
                "what collect or an import began to write is not written yet".to_owned(),
                "ask again in some minutes",
            ));
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// `settings`: what a person wrote, each file with its name.
pub(super) async fn state(
    store: &Store,
    target: &Target,
    settings: Vec<(String, Vec<u8>)>,
    nights: Option<u32>,
) -> Result<Turn, Error> {
    let Some(lock) = lock(store).await? else {
        return Ok(Turn::Waits(Waits::Other));
    };
    let saver = Saver::open(store, target).await?;
    let (here, stored) = (saver.shelf(None).await?, stored(store).await?);
    let at = now(store).await?;
    let at = match here.best(What::Day(at.day)) {
        Some(open) => after(store, open).await?,
        None => at,
    };
    let pg = &lock.pg;
    let all: BTreeSet<What> = stored.keys().copied().collect();
    // First what nobody needs, and then the state, whose list says from which day on the days are there.
    let from = match (plan::needed(&here, &all), here.whole(What::State)) {
        (Some(day), _) => Some(day),
        (None, Some(before)) => {
            let before = folder(&saver.installation, What::State, before);
            super::list::read(target, &before)
                .await?
                .and_then(|l| l.from)
        }
        (None, None) => None,
    };
    let from = match from {
        Some(day) => day,
        None => written(pg, None).await?.first().copied().unwrap_or(at.day),
    };
    saver.forget(plan::goes(&here, &all, at, nights)).await?;

    let draft = saver.draft(What::State, at).await?;
    let has_copy = |what: &What| matches!(what, What::Month(_)) && here.whole(*what).is_some();
    let months = here.all().filter(has_copy);
    let mut list = List {
        form: FORM,
        from: Some(from),
        months: months.map(|month| month.to_string()).collect(),
        postgres: postgres::save(pg, &draft).await?,
        ..List::default()
    };
    for table in clickhouse(Saved::Whole) {
        let table = Shape::of(store, table.name).await?;
        let stretch = Stretch {
            from: &table,
            into: &table,
            which: Which::All,
        };
        list.clickhouse
            .push(rows::save(store, &draft, stretch).await?);
    }
    for (what, changed) in &stored {
        let is_saved = |saved: Stamp| saved > *changed;
        if !what.is_of_tray() && !here.whole(*what).is_some_and(is_saved) {
            saver.anew(*what).await?;
        }
    }
    for (name, text) in settings {
        list.settings.push(draft.put(name, text.into()).await?);
    }
    let disk: u64 = store
        .clickhouse()
        .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE database = currentDatabase() AND active")
        .fetch_one()
        .await
        .map_err(ch_error("read the size of the record"))?;
    list.disk_bytes = Some(disk);
    list.events = Some(told::by_day(store).await?);
    let open = told::open(store, target, &saver.installation, &here, at.day).await?;
    list.open = open.map(|(_, events)| events);
    // Last: every number that a row of these copies names was given before.
    let numbers = pg
        .query(
            "SELECT sequencename::text, last_value FROM pg_sequences \
             WHERE schemaname = current_schema() AND last_value IS NOT NULL",
            &[],
        )
        .await
        .map_err(pg_error("read the last numbers"))?;
    list.numbers = numbers.iter().map(|r| (r.get(0), r.get(1))).collect();
    // So the `counted` of this state names the counts that have a copy now, and no other.
    let counts = |what: &&What| matches!(what, What::Count(_));
    if counted(store).await? != all.iter().filter(counts).copied().collect() {
        return Err(replaced());
    }
    draft.end(&list).await?;
    installation::saved(pg, at.time()).await?;
    Ok(Turn::Done)
}

/// What is to save on a day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Due {
    /// These, one after the other; none: nothing is due.
    These(Vec<What>),
    /// Nobody knows before this: a copy would have events that are about to go.
    Waits(Waits),
}

pub(super) async fn due(store: &Store, target: &Target, today: Date) -> Result<Due, Error> {
    if is_undoing(store).await? {
        return Ok(Due::Waits(Waits::Undo));
    }
    let saver = Saver::open(store, target).await?;
    let (here, stored) = (saver.shelf(None).await?, stored(store).await?);
    // Those of the tray can be saved yet.
    let mut wrote = written(store.postgres(), Some(today)).await?;
    for day in in_tray(store).await? {
        wrote.remove(&day);
    }
    let all = stored.into_keys().collect();
    Ok(Due::These(plan::due(&here, &all, &wrote, today)))
}

/// The days of which the tray has rows, also those that are not over.
pub(super) async fn in_tray(store: &Store) -> Result<Vec<Date>, Error> {
    let trays: Vec<String> = clickhouse(Saved::Tray).map(tray).collect();
    let days: Vec<i64> = store
        .clickhouse()
        .query(
            "SELECT DISTINCT toInt64(partition_id) AS day FROM system.parts \
             WHERE database = currentDatabase() AND active AND rows > 0 AND table IN ? ORDER BY day",
        )
        .bind(&trays)
        .fetch_all()
        .await
        .map_err(ch_error("read the days of the tray"))?;
    Ok(days.into_iter().map(Date::from_days).collect())
}

/// A whole night at once, for a person who waits: the days of the tray with that of today, the state, and each month that
/// is due, or with `all` each one. `begins` is told of each thing before it is saved. Returns the night that it is.
pub async fn at_once(
    store: &Store,
    target: &Target,
    settings: Vec<(String, Vec<u8>)>,
    all: bool,
    mut begins: impl FnMut(What) + Send,
) -> Result<Date, Error> {
    let done = |turn| match turn {
        Turn::Done => Ok(()),
        _ => Err(failed(
            "another process of this installation saves or restores".to_owned(),
            "wait for its end",
        )),
    };
    if all {
        new_target(store).await?;
    }
    for of in in_tray(store).await? {
        begins(What::Day(of));
        done(day(store, target, of).await?)?;
    }
    begins(What::State);
    // The worker takes the old nights away.
    done(state(store, target, settings, None).await?)?;
    let today = now(store).await?.day;
    let due = match due(store, target, today).await? {
        Due::These(_) if all => stored(store).await?.into_keys().collect(),
        Due::These(these) => these,
        Due::Waits(_) => {
            return Err(failed(
                "the days are saved; the months wait until the events of an import that is undone are gone"
                    .to_owned(),
                "bigbrotr removed: how far that is",
            ));
        }
    };
    for what in due {
        begins(what);
        done(anew(store, target, what).await?)?;
    }
    told::ended(store, target).await?;
    Ok(today)
}

pub(super) async fn anew(store: &Store, target: &Target, what: What) -> Result<Turn, Error> {
    let Some(_lock) = lock(store).await? else {
        return Ok(Turn::Waits(Waits::Other));
    };
    Saver::open(store, target).await?.anew(what).await?;
    Ok(Turn::Done)
}

/// Lets go of the target of yesterday: the next copy goes to whichever `BIGBROTR_BACKUP_URL` names.
pub async fn new_target(store: &Store) -> Result<(), Error> {
    on_its_disk(store).await?;
    installation::new_target(store.postgres()).await
}

async fn on_its_disk(store: &Store) -> Result<(), Error> {
    match has_its_disk(store).await? {
        true => Ok(()),
        false => Err(refused(
            "ClickHouse is not on the disk that was saved: it began again on an empty one, or another one is mounted".to_owned(),
            "mount the disk that it had\n\
             bigbrotr init --restore <target>: the record comes back, in a new folder",
        )),
    }
}

/// Whether ClickHouse still has the record of which the last state was saved. `false`: its disk was lost or is another one.
pub(super) async fn has_its_disk(store: &Store) -> Result<bool, Error> {
    match installation::database(store.postgres()).await? {
        Some(had) => Ok(database(store).await? == Some(had)),
        None => Ok(true),
    }
}

/// The days on which the record got rows, before `before`.
pub(super) async fn written(
    pg: &impl tokio_postgres::GenericClient,
    before: Option<Date>,
) -> Result<BTreeSet<Date>, Error> {
    let before = before.and_then(|day| i32::try_from(day.days()).ok());
    // By writer, as the index is.
    let rows = pg
        .query(
            "SELECT DISTINCT writer, insert_day FROM batch WHERE insert_day < coalesce($1, insert_day + 1)",
            &[&before],
        )
        .await
        .map_err(pg_error("read the days of the record"))?;
    let days = rows
        .iter()
        .map(|r| Date::from_days(i64::from(r.get::<_, i32>(1))));
    Ok(days.collect())
}
