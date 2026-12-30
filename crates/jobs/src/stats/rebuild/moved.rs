//! The tables that count canonical relays, after another relay map is loaded (docs/spec/statistics.md#moved). An alias
//! moves the counts of the events of its address alone, so a table that is a sum over events gives back what these events
//! gave it by the map before and takes what they give by the loaded one; a monthly table runs their months again; one that
//! no changed address touches stays as it is. What is left is built again whole.

use std::collections::BTreeMap;

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use clickhouse::Row;
use serde::Deserialize;

use super::{
    Ended, Table, copied_samples, find, insert_day, kept_canon, loaded, lock_of, months_of,
    not_built,
};
use crate::Error;
use crate::stats::day::LOCK;
use crate::stats::day::pass::{self, Source, Wanted};
use crate::stats::day::step::{self, Step};
use crate::stats::failed::{self, Piece};
use crate::stats::monthly::{self, marks};
use crate::stats::run::place::{self, Settled, Target};
use crate::stats::run::{
    self, FROM_EVENTS, FROM_SIGHTINGS, Job, Limits, Session, Sliced, count, each_sliced,
    is_over_memory, removed,
};
use crate::stats::sql;

/// The tables whose rows are sums over events.
const SUMS: [&str; 9] = [
    "relay_day",
    "relay_kind_month",
    "seen_day",
    "replication",
    "author_relay",
    "arrival_spread",
    "relay_lag",
    "relay_first",
    "restricted_served",
];
/// Those of them that also ask which relays an author declared, so a list that names a changed address moves them.
const OF_LISTS: [&str; 2] = ["relay_lag", "relay_first"];
const SPAN: &str = "relay_span";
/// With more than one event of this many a whole rebuild costs less (start value): each event is counted twice, and the
/// record is read for its other sightings and its body.
const SHARE: u64 = 4;

/// The tables that the repair makes for itself, `<name>_part`, and what follows the name in their `CREATE TABLE`.
const MAP: (&str, &str) = (
    "map",
    "(relay UInt32, was UInt32, now UInt32) ENGINE = MergeTree ORDER BY relay",
);
const MOVED: (&str, &str) = (
    "moved",
    "(created_at UInt64, id FixedString(32), ins UInt16 DEFAULT 0) ENGINE = MergeTree ORDER BY (created_at, id)",
);
const LOST: (&str, &str) = (
    "lost",
    "(relay UInt32, canonical UInt32) ENGINE = MergeTree ORDER BY relay",
);
const SIGHTINGS: (&str, &str) = (
    "sightings",
    "AS sightings ENGINE = MergeTree ORDER BY (created_at, id)",
);
const EVENTS: (&str, &str) = (
    "events",
    "(kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32), tags Array(Array(String)), \
      content String, content_len UInt32, level Enum8('meta' = 10, 'lean' = 20, 'full' = 30), ver UInt32, ins UInt16) \
     ENGINE = MergeTree ORDER BY (created_at, id)",
);

/// The events of the changed addresses, by the map before and by the loaded one.
const WAS: Source = Source {
    sightings: "sightings_part",
    events: "events_part",
    canon: place::CANON_WAS,
};
const NOW: Source = Source {
    canon: Source::RECORD.canon,
    ..WAS
};

/// What a run did with the tables that it was asked for.
#[derive(Default)]
pub(super) struct Done {
    /// The tables that count by the loaded map now, or whose months wait for it by the rule of their job.
    pub(super) ended: Vec<Ended>,
    /// Those that need a whole rebuild.
    pub(super) left: Vec<&'static str>,
}

/// How much the record has of the changed addresses (`moved_touches.sql`).
#[derive(Clone, Copy, Row, Deserialize)]
struct Touches {
    addresses: u64,
    sightings: u64,
    authors: u64,
    sessions: u64,
    samples: u64,
    audits: u64,
}

impl Touches {
    /// Whether another map can move a row of `table`.
    fn of(self, table: Table) -> bool {
        self.addresses > 0
            && match table.name() {
                name if OF_LISTS.contains(&name) => self.sightings + self.authors > 0,
                name if SUMS.contains(&name) || name == SPAN || name == "author_dist" => {
                    self.sightings > 0
                }
                "coverage_span" | "coverage_month" => self.sessions > 0,
                "id_checks" => self.samples > 0,
                "relay_removal_month" => self.audits + self.sessions > 0,
                _ => true,
            }
    }
}

/// Brings each of `tables` to the loaded map. `None`: another process works on one of them, and nothing changed. It waits
/// while a day of the day job or a month of the monthly tables runs.
pub(super) async fn run(
    job: Job<'_>,
    tables: &[&'static str],
    limits: Limits,
) -> Result<Option<Done>, Error> {
    let session = Session::open(job).await?;
    let mut locks: Vec<String> = tables.iter().map(|table| lock_of(table)).collect();
    for lock in &locks {
        if !session.try_lock(lock).await? {
            return Ok(None);
        }
    }
    for lock in [LOCK, monthly::LOCK] {
        session.lock(lock).await?;
        locks.push(lock.to_owned());
    }
    let canon = loaded(job).await?;
    // The tables that count by one map up to one day go together.
    let mut groups: BTreeMap<(i32, Day), Vec<(Table, Derived)>> = BTreeMap::new();
    for name in tables {
        let table = find(name)?;
        let row = derived::get(&session.pg, name).await?;
        let row = row.ok_or_else(|| not_built(name))?;
        groups
            .entry((row.canon, row.done_ins))
            .or_default()
            .push((table, row));
    }
    let mut done = Done::default();
    for ((was, day), tables) in groups {
        let group = Group {
            job,
            session: &session,
            was,
            canon,
            day: insert_day(day)?,
            limits,
        };
        let ran = group.run(&tables, &mut done).await;
        if let Err(error) = &ran {
            for (table, _) in &tables {
                let name = table.name();
                let is_left = done.left.contains(&name);
                if !is_left && done.ended.iter().all(|ended| ended.table != name) {
                    failed::note(&session, name, Piece::Map, error).await;
                }
            }
        }
        // The copies can be a large part of the disk, so they go after an error too, which is the one to report.
        let swept = sweep(job, &session).await;
        ran.and(swept)?;
    }
    for lock in &locks {
        session.unlock(lock).await?;
    }
    Ok(Some(done))
}

/// Drops what a repair made for itself, also one that was killed. `session` holds `day_pass`, and proves it before the
/// first drop: the tables of a run that lost it are those of the next one.
pub(in crate::stats) async fn sweep(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const KIND: &str = "moved_left";
    let parts = [MAP, MOVED, LOST, SIGHTINGS, EVENTS].map(|(name, _)| format!("{name}_part"));
    let slices = [SIGHTINGS, EVENTS].map(|(name, _)| format!("{name}_slice"));
    let sums = SUMS.iter().chain([&SPAN]);
    let asides = sums.flat_map(|table| [format!("{table}_was"), format!("{table}_now")]);
    let made = parts.into_iter().chain(slices).chain(asides);
    let names: Vec<String> = made.chain([place::CANON_WAS.to_owned()]).collect();
    let sql = "SELECT name FROM system.tables WHERE database = currentDatabase() \
               AND name IN {names:Array(String)} ORDER BY name";
    let left: Vec<String> = run::read(job, sql, &[("names", names.into())], KIND).await?;
    if left.is_empty() {
        return Ok(());
    }
    session.prove().await?;
    for name in left {
        place::drop_left(job.store, session, &name).await?;
    }
    Ok(())
}

/// The tables that count by the map `was` up to the insert day `day`.
struct Group<'a> {
    job: Job<'a>,
    session: &'a Session,
    was: i32,
    canon: i32,
    day: u16,
    limits: Limits,
}

impl Group<'_> {
    async fn run(&self, tables: &[(Table, Derived)], done: &mut Done) -> Result<(), Error> {
        const FILE: &str = "moved_touches";
        place::part(self.job.store, MAP.0, MAP.1).await?;
        let versions = [("was", self.was.into()), ("now", self.canon.into())];
        self.send("moved_map", &versions).await?;
        let found: Vec<Touches> = run::rows(self.job, sql::load(FILE)?, &[], FILE).await?;
        let Some(&touches) = found.first() else {
            return Ok(());
        };
        let mut steps = Vec::new();
        let gone = self.gone().await?;
        for (table, row) in tables {
            let name = table.name();
            match table {
                Table::Month(table) => {
                    let months = self.months(*table, touches).await?;
                    self.settle(name).await?;
                    marks::set(self.job, self.session, *table, self.canon, &months).await?;
                    done.ended.push(self.ended(name, row.epoch));
                }
                _ if !touches.of(*table) => {
                    let (canon, kept) = (self.canon, self.kept(*table).await?);
                    let same = |row: &mut Derived| (row.canon, row.canon_removed) = (canon, kept);
                    self.settle(name).await?;
                    self.session.change(self.job, name, same).await?;
                    done.ended.push(self.ended(name, row.epoch));
                }
                // After a removal a table whose rows name no month still has what the removed months gave it, under the
                // relays of the map before, and no count says how much. Nor does one say by which lists an event was
                // counted, once the lists were read again and one of them lost its relays or got some.
                Table::Day(step)
                    if (SUMS.contains(&name) || name == SPAN)
                        && (step.month.is_some() || gone.1.is_empty())
                        && (!step.rests_on_sources()
                            || step::stands_on_sources(self.job, self.session, step).await?) =>
                {
                    steps.push((*step, row.epoch));
                }
                _ => done.left.push(name),
            }
        }
        let mut nexts = self.events(&steps, touches).await?;
        if nexts.is_none() && touches.authors > 0 {
            // The authors whose lists name a changed address can have most of the events, when few are on it.
            let (of_lists, others): (Vec<_>, Vec<_>) =
                (steps.into_iter()).partition(|(step, _)| OF_LISTS.contains(&step.table));
            done.left
                .extend(of_lists.iter().map(|(step, _)| step.table));
            steps = others;
            if !of_lists.is_empty() {
                nexts = self.events(&steps, touches).await?;
            }
        }
        let Some(nexts) = nexts else {
            done.left.extend(steps.iter().map(|(step, _)| step.table));
            return Ok(());
        };
        // A removal that began meanwhile (docs/spec/statistics.md#moved): one of the two counts can have its months as
        // removed and the other not, so nothing goes in place, and the next run counts again.
        if self.gone().await? != gone {
            return Ok(());
        }
        for ((step, epoch), next) in steps.into_iter().zip(nexts) {
            if !self.adds_up(step).await? {
                done.left.push(step.table);
            } else if self.put(step, next).await? {
                done.ended.push(self.ended(step.table, epoch + 1));
            }
        }
        Ok(())
    }

    /// Takes the failure of the map away, just before the checkpoint that makes `table` count by the loaded one: another
    /// table of the run that fails after it brings none back, for this one is not tried again.
    async fn settle(&self, table: &str) -> Result<(), Error> {
        failed::settle(self.session, table, Piece::Map).await?;
        Ok(())
    }

    /// The months that are removed from `events` and from `sightings`.
    async fn gone(&self) -> Result<(Vec<u32>, Vec<u32>), Error> {
        let of_events = months_of(self.job, FROM_EVENTS).await?;
        Ok((of_events, months_of(self.job, FROM_SIGHTINGS).await?))
    }

    fn ended(&self, table: &'static str, epoch: i32) -> Ended {
        Ended {
            table,
            epoch,
            day: self.day.into(),
            not_counted: Vec::new(),
        }
    }

    /// The map of the rows of the removed months, which no other one can move.
    async fn kept(&self, table: Table) -> Result<Option<i32>, Error> {
        if !table.keeps() {
            return Ok(None);
        }
        let gone = match table {
            Table::Day(step) if step.of_samples() => copied_samples(self.job).await?,
            _ => months_of(self.job, table.removals()).await?,
        };
        kept_canon(self.job, table.name(), &gone).await
    }

    async fn send(&self, file: &'static str, params: run::Params<'_>) -> Result<(), Error> {
        run::statement(self.job, self.session, sql::load(file)?, params, file).await
    }

    /// The months of `created_at` with sightings of the changed addresses, each with their number. A list, a session or an
    /// audit of such an address says something of the events of other months too: then every month of a table that reads
    /// them.
    async fn months(
        &self,
        table: monthly::Table,
        touches: Touches,
    ) -> Result<BTreeMap<u32, u64>, Error> {
        const FILE: &str = "moved_months";
        let mut months = BTreeMap::new();
        let of_others = match table.reads {
            Some(monthly::Reads::Lists) => touches.authors,
            Some(monthly::Reads::Groups) => touches.audits,
            Some(monthly::Reads::Requests | monthly::Reads::Holders) => {
                touches.audits + touches.sessions
            }
            Some(monthly::Reads::Expected) => touches.authors + touches.audits + touches.sessions,
            _ => 0,
        };
        if of_others > 0 {
            let every = monthly::months(self.job, self.session, table).await?;
            months.extend(every.into_iter().map(|month| (month, 0)));
        }
        if touches.sightings > 0 {
            let found: Vec<(u32, u64)> = run::rows(self.job, sql::load(FILE)?, &[], FILE).await?;
            months.extend(found);
        }
        Ok(months)
    }

    /// The new `<table>_next` of each of `steps`: its rows, less those that the events of the changed addresses gave it by
    /// the map before, and those that they give it by the loaded one. `None`: these events are a large part of the
    /// archive, or a statement does not fit the memory; the rebuild has them in smaller parts, one month at a time.
    async fn events(
        &self,
        steps: &[(&'static Step, i32)],
        touches: Touches,
    ) -> Result<Option<Vec<Settled>>, Error> {
        if steps.is_empty() {
            return Ok(Some(Vec::new()));
        }
        match self.counted(steps, touches).await {
            Err(error) if is_over_memory(&error) => Ok(None),
            nexts => nexts,
        }
    }

    async fn counted(
        &self,
        steps: &[(&'static Step, i32)],
        touches: Touches,
    ) -> Result<Option<Vec<Settled>>, Error> {
        const FILE: &str = "moved_share";
        let store = self.job.store;
        place::part(store, MOVED.0, MOVED.1).await?;
        let of_lists = (steps.iter()).any(|(step, _)| OF_LISTS.contains(&step.table));
        let lists = [("lists", (of_lists && touches.authors > 0).into())];
        self.send("moved_events", &lists).await?;
        let share: Vec<(u64, u64)> = run::rows(self.job, sql::load(FILE)?, &[], FILE).await?;
        if (share.iter()).any(|&(moved, all)| moved.saturating_mul(SHARE) > all) {
            return Ok(None);
        }
        self.copy().await?;
        place::canon_was(store, self.was).await?;
        for (source, aside) in [(WAS, "was"), (NOW, "now")] {
            // `day_new` stays empty: a new event is the same one by both maps.
            let wanted = Wanted {
                tables: &[pass::PAIRS, pass::EVENTS],
                kinds: &[],
                source,
            };
            let (days, k) = ((0, self.day), self.limits.k);
            let cells = pass::fill(self.job, self.session, wanted, days, 0..=u64::MAX, k).await?;
            for (step, _) in steps {
                let (job, session) = (self.job, self.session);
                let made = step::made(job, session, step, days, &cells, self.limits, source);
                place::aside(store, made.await?, aside).await?;
            }
        }
        let mut nexts = Vec::new();
        for (step, _) in steps {
            let next = place::next(store, step.table).await?;
            if step.table == SPAN {
                let gone = months_of(self.job, FROM_SIGHTINGS).await?;
                let params = [("d2", self.day.into()), ("removed_sg", gone.into())];
                place::part(store, LOST.0, LOST.1).await?;
                self.send("relay_span_lost", &[]).await?;
                self.send("relay_span_moved", &params).await?;
            } else {
                self.difference(step.table).await?;
            }
            nexts.push(run::settled(self.job, self.session, next).await?);
        }
        // They hold every moved event, and the next day takes their size for that of a day (`day::no_room`).
        self.session.prove().await?;
        for table in pass::TABLES {
            place::renew(store, table).await?;
        }
        Ok(Some(nexts))
    }

    /// Copies the sightings and the bodies of the events of `moved_part`, so that the two counts read no more of the
    /// record. A statement holds the ids of its slice and no copy, so the time of the one before it says how many events
    /// the next one takes, whatever number of copies they have.
    async fn copy(&self) -> Result<(), Error> {
        let (days, tables) = ((0, 0), [("moved_part", 1)]);
        let k = self.limits.k;
        let cells = count(self.job, &tables, days, 0..=u64::MAX, k)
            .await?
            .cells(k);
        // The bodies are found by 8 bytes of an id, so one statement takes more events, and it begins with all that fit: it
        // reads its month whole whatever its slice.
        let bodies = k.saturating_mul(pass::KNOWN_SLICES);
        for ((table, form), file, sizes) in [
            (SIGHTINGS, "moved_sightings", (k, pass::FIRST)),
            (EVENTS, "moved_bodies", (bodies, bodies)),
        ] {
            place::part(self.job.store, table, form).await?;
            let fill = Sliced {
                target: Target::Part(table),
                sql: sql::load(file)?,
                params: &[],
                tables: &tables,
                days,
            };
            each_sliced(self.job, self.session, fill, &cells, sizes).await?;
        }
        Ok(())
    }

    /// Fills `<table>_next` with the rows of `table`, less those of `<table>_was`, and those of `<table>_now`.
    async fn difference(&self, table: &str) -> Result<(), Error> {
        let columns = self.columns(table).await?;
        let of = |is_key: bool| {
            let of = columns.iter().filter(move |column| column.is_key == is_key);
            of.map(|column| column.name.as_str())
        };
        let keys = of(true).collect::<Vec<_>>().join(", ");
        let numbers = of(false).collect::<Vec<_>>().join(", ");
        let each = |form: &dyn Fn(&str) -> String| of(false).map(form).collect::<Vec<_>>();
        let sums = each(&|name| {
            format!("sum(if(_table = '{table}_was', -1, 1) * toInt64({name})) AS sum_{name}")
        });
        let any = each(&|name| format!("sum_{name} != 0"));
        let casts = (columns.iter().filter(|column| !column.is_key))
            .map(|column| format!("CAST(sum_{}, '{}')", column.name, column.kind))
            .collect::<Vec<_>>();
        let sql = sql::load("moved_difference")?
            .replace("{{table}}", table)
            .replace("{{keys}}", &keys)
            .replace("{{numbers}}", &numbers)
            .replace("{{casts}}", &casts.join(", "))
            .replace("{{sums}}", &sums.join(", "))
            .replace("{{any}}", &any.join(" OR "));
        let kind = format!("{table}.difference");
        run::statement(self.job, self.session, &sql, &[], &kind).await
    }

    async fn columns(&self, table: &str) -> Result<Vec<Column>, Error> {
        let sql = "SELECT name, type AS kind, is_in_sorting_key = 1 AS is_key FROM system.columns \
                   WHERE database = currentDatabase() AND table = {table:String} ORDER BY position";
        run::read(self.job, sql, &[("table", table.into())], "moved_columns").await
    }

    /// Whether `<table>_next` can be the count of the record: no number under zero, and no row of an address that is an
    /// alias now, but for a removed month. The rows of events that a removal took stay by the map before, and only a
    /// rebuild leaves them out.
    async fn adds_up(&self, step: &Step) -> Result<bool, Error> {
        let table = step.table;
        let columns = self.columns(table).await?;
        let mut wrong: Vec<String> = columns
            .iter()
            .filter(|column| !column.is_key && column.kind == "UInt64" && table != SPAN)
            .map(|column| format!("{} > 9223372036854775807", column.name))
            .collect();
        if columns.iter().any(|column| column.name == "relay") {
            let kept = step.month.map_or_else(String::new, |month| {
                format!("AND NOT has({{gone:Array(UInt32)}}, toUInt32({month}))")
            });
            wrong.push(format!(
                "relay IN (SELECT relay FROM map_part WHERE now != relay) {kept}"
            ));
        }
        if wrong.is_empty() {
            return Ok(true);
        }
        let sql = format!(
            "SELECT count() FROM {table}_next WHERE {}",
            wrong.join(" OR ")
        );
        let gone: Vec<u32> = (removed(self.job, FROM_SIGHTINGS).await?.iter())
            .map(|removed| removed.0)
            .collect();
        let kind = format!("{table}.adds_up");
        let found: Vec<u64> = run::rows(self.job, &sql, &[("gone", gone.into())], &kind).await?;
        Ok(found == [0])
    }

    /// Puts `next` in the place of the table of `step`. The mark comes before it: a run that stops between the exchange and
    /// its checkpoint would move the same events again, so the table is built whole then. `false`: another map was loaded
    /// meanwhile, so a statement may have counted by it, and the table stays as it is for the next run.
    async fn put(&self, step: &'static Step, next: Settled) -> Result<bool, Error> {
        let table = step.table;
        let kept = self.kept(Table::Day(step)).await?;
        let session = self.session;
        session.prove().await?;
        let canon = loaded(self.job).await?;
        if canon != self.canon {
            return Ok(false);
        }
        session
            .change(self.job, table, |row| row.state = State::Rebuilding)
            .await?;
        place::exchange(self.job.store, next, self.day.into()).await?;
        self.settle(table).await?;
        session
            .change(self.job, table, |row| {
                row.state = State::Ok;
                row.canon = canon;
                row.canon_removed = kept;
                row.epoch += 1;
            })
            .await?;
        Ok(true)
    }
}

/// A column of a table, and whether it is in the key.
#[derive(Row, Deserialize)]
struct Column {
    name: String,
    kind: String,
    is_key: bool,
}
