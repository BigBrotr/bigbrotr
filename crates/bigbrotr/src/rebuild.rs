//! `bigbrotr rebuild <table>`: one derived table built again in the foreground (docs/spec/cli.md#rebuild). A locator is
//! rebuilt by the store and a statistics table by the jobs, and each of them says which names it takes. `--drop-removed`
//! takes numbers away that nothing can compute again, so a person reads its plan and names the table first; the run then
//! removes the months of that plan and no other one.

use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::clock;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::questions::COUNTS;
use bigbrotr_core::time::Partition;
use bigbrotr_jobs::stats::monthly;
use bigbrotr_jobs::stats::rebuild::{self as statistics, Leaving, Said};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::rebuild::{self as locators, MonthDone, Rebuild};
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::ops::{Checked, REBUILT};
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::runtime::Runtime;

use crate::cli::{Action, Class, Confirm, Failure, Global, Out, RebuildArgs, Style};
use crate::config;
use crate::date::Date;
use crate::login::User;
use crate::render::form::{DOT, span, thousands};
use crate::render::plan;
use crate::render::screen::words;

// docs/spec/cli.md#rebuild.
/// `bigbrotr.maintain.rebuild/1`: a rebuild that ended, or with `--dry-run` its plan.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RebuildDoc {
    pub(crate) format: RebuildFormat,
    pub(crate) ok: bool,
    /// Whether this was only the plan of `--drop-removed`: nothing was changed.
    pub(crate) dry_run: bool,
    /// Whether a person may stop the run, and what a stop leaves.
    pub(crate) stop: Stop,
    /// The table built again.
    pub(crate) table: String,
    /// `null` for a locator, which has no epoch and no insert-day limit, and with `dry_run`.
    pub(crate) statistics: Option<Statistics>,
    /// With `--drop-removed`, what leaves the table; `null` without it.
    pub(crate) drop: Option<Dropped>,
    /// The months of the record read into the table, oldest first: `YYYY-MM`, `before 2020` or `from 2040`. Empty for a
    /// statistics table that is made in one step.
    pub(crate) months: Vec<Month>,
    /// The whole run, the waits for the governor between months included.
    pub(crate) elapsed_s: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum RebuildFormat {
    #[serde(rename = "bigbrotr.maintain.rebuild/1")]
    V1,
}

/// What a rebuild of a statistics table says beyond the months.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Statistics {
    /// The epoch of the table after the rebuild, one more than before it.
    pub(crate) epoch: u32,
    /// The last insert day in the table, `YYYY-MM-DD`: the last closed one at the start, or for a table made from other
    /// tables the last one that they hold. The daily job goes on after it.
    pub(crate) insert_day: String,
    /// The rows that the rebuild wrote.
    pub(crate) rows: u64,
    /// The months that `prune` or `keep` removed and that the table counts no more, but for what came again.
    pub(crate) not_counted: Vec<String>,
}

/// The plan of `--drop-removed`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Dropped {
    /// The months that `prune` or `keep` removed from the record and that the table still counts, oldest first. A month
    /// of which it has only events that came again is not one of them.
    pub(crate) months: Vec<String>,
    /// The rows of those months in the table.
    pub(crate) rows: u64,
    /// The tables made from this one that lose those months too, when they are counted again.
    pub(crate) tables: Vec<String>,
    /// For a table whose rows have no month: the removed months, which no rebuild of it counts. No question is asked.
    pub(crate) not_counted: Vec<String>,
    /// The tables that this one is made from and whose numbers it counts: with no month in its rows, what they hold now;
    /// else those that still count every one of `months`, so that nothing goes for good.
    pub(crate) made_from: Vec<String>,
    /// What a row of a month that stays needs of the removed ones, for a table that has such rows: they can go or change
    /// too. Else `null`.
    pub(crate) depends_on: Option<String>,
}

/// One month of a rebuild.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Month {
    /// The month, `YYYY-MM`.
    pub(crate) month: String,
    /// The inserts of the month, without the wait for the governor before it.
    pub(crate) took_s: f64,
}

/// A table that a rebuild can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Table {
    Locator(Locator),
    /// Built beside the old one, which it replaces at the last step.
    Statistics(&'static str),
    /// Each month is replaced in the table when its new rows are made.
    Monthly(&'static str),
}

impl Table {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Table::Locator(tbl) => tbl.as_str(),
            Table::Statistics(name) | Table::Monthly(name) => name,
        }
    }
}

/// The locators and the statistics tables of this build, from the code that rebuilds them.
fn tables() -> Result<Vec<Table>, bigbrotr_jobs::Error> {
    let monthly = monthly::tables()?;
    let statistics = statistics::names()?.into_iter().map(|name| {
        if monthly.iter().any(|table| table.name == name) {
            Table::Monthly(name)
        } else {
            Table::Statistics(name)
        }
    });
    Ok(REBUILT
        .into_iter()
        .map(Table::Locator)
        .chain(statistics)
        .collect())
}

/// The table `name`, or the reason that no rebuild takes it: it is a record table or no table.
fn table(name: &str) -> Result<Table, Failure> {
    let tables = tables()
        .map_err(|e| Failure::internal(format!("{name} cannot be rebuilt"), e.to_string()))?;
    if let Some(&table) = tables.iter().find(|table| table.name() == name) {
        return Ok(table);
    }
    let names = |locators: bool| -> String {
        let names: Vec<&str> = tables
            .iter()
            .filter(|table| matches!(table, Table::Locator(_)) == locators)
            .map(|table| table.name())
            .collect();
        names.join(", ")
    };
    Err(Failure::usage(
        format!("{name} cannot be rebuilt"),
        format!(
            "a rebuild takes a locator ({}) or a statistics table ({}), and never a record table such as events, whose \
             rows only relays give; nothing was changed",
            names(true),
            names(false)
        ),
        vec!["bigbrotr rebuild id_index".into()],
    ))
}

/// The table name first, so a record table or an unknown name reaches no engine and changes nothing; then the file, then
/// the engines. A rebuild takes the job lock `rebuild:<table>` and waits for the governor before each month; a line per
/// month as it ends, then the last lines. With collect stopped the wait is a governor tick of its own under
/// `disk_free_min` of the file of `-c`, so without that value the command is refused.
pub(crate) fn command(args: &RebuildArgs, global: &Global, out: &Out) -> u8 {
    let table = match table(&args.table) {
        Ok(table) => table,
        Err(failure) => return failure.print(out),
    };
    if args.drop_removed && matches!(table, Table::Locator(_)) {
        let name = table.name();
        return Failure::usage(
            format!("rebuild {name} takes no --drop-removed"),
            "a locator has no removed month to drop: it is built from the record as it is; nothing was changed".into(),
            vec![format!("bigbrotr rebuild {name}")],
        )
        .print(out);
    }
    // A name that is not the table's refuses here, before the engines.
    if let Some(given) = args.confirm.as_deref().filter(|_| !args.dry_run)
        && let Err(failure) = confirmed(table.name(), |action| action.confirm(Some(given)))
    {
        return failure.print(out);
    }
    let Some(file) = crate::file_of_store(global, config::seeds::Seeds::load()) else {
        return Failure::config(
            "rebuild does not start".into(),
            "rebuild needs disk_free_min of [resources], and the configuration file was not read or did not \
             pass its check"
                .into(),
            vec![
                "run it with the file of this install: -c <file> or BIGBROTR_CONFIG; bigbrotr config check -c <file> \
                 names its errors"
                    .into(),
            ],
        )
        .print(out);
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let connected = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        store
            .with_disk(crate::machine::disk_folder().as_deref())
            .await
    });
    let store = match connected {
        Ok(store) => store,
        Err(e) => return Failure::store(&e).print(out),
    };
    let run = Run {
        table,
        store,
        postgres_url: pg,
        file,
        runtime,
        out,
    };
    let ran = match table {
        Table::Locator(tbl) => run.locator(tbl),
        Table::Statistics(name) | Table::Monthly(name) => run.statistics(name, args),
    };
    match ran {
        Ok(doc) => out.document(&doc, |style| rebuilt_text(&doc, style)),
        Err(code) => code,
    }
}

/// `check` on the action of `rebuild <table> --drop-removed` (docs/spec/cli.md#rules).
fn confirmed<T>(
    table: &str,
    check: impl FnOnce(&Action<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    check(&Action {
        title: "rebuild --drop-removed",
        effect: "takes removed months out of the table",
        command: &format!("bigbrotr rebuild {table} --drop-removed"),
        name: table,
        also: None,
        asks: "the table",
    })
}

/// A rebuild with its engines. Each `Err` is the exit code after the problem is printed.
struct Run<'a> {
    table: Table,
    store: Store,
    postgres_url: String,
    file: Checked,
    runtime: Runtime,
    out: &'a Out,
}

/// How far a rebuild of a statistics table is.
#[derive(Default)]
struct Progress {
    stage: Stage,
    months: Vec<Month>,
}

/// What a stop leaves (`Said`).
#[derive(Clone, Copy, Default)]
enum Stage {
    #[default]
    NotBegun,
    Began,
    InPlace,
    Ended,
}

impl Run<'_> {
    fn locator(&self, tbl: Locator) -> Result<RebuildDoc, u8> {
        let (table, out) = (self.table.name(), self.out);
        let started = Instant::now();
        out.step(|style| first_line(table, None) + &plan::stop(&stop(self.table), style));
        let mut months = 0;
        let ran = self.runtime.block_on(async {
            let mut month = |m: &MonthDone| {
                months += 1;
                out.step(|style| month_line(&m.month, m.ms, style));
            };
            let work = locators::run(&self.store, tbl, self.file.disk_free_min, &mut month);
            interrupt::until(interrupt::ctrl_c(), work)
                .await
                .transpose()
        });
        match ran {
            Ok(Some(Rebuild::Done(done))) => {
                let months = done.months.into_iter().map(|m| Month {
                    month: m.month,
                    took_s: seconds(m.ms),
                });
                Ok(self.doc(started, months.collect()))
            }
            // A run of a person takes no turns, so it waits at the history guard and never ends there.
            Ok(Some(Rebuild::Busy | Rebuild::HistoryGuard)) => Err(self.busy()),
            Ok(None) => Err(self.interrupted(
                format!(
                    "rebuild {table} stopped: {months} month{} in the table; until a rebuild of it ends, a read can miss \
                     a stored event",
                    if months == 1 { " is" } else { "s are" }
                ),
                "",
            )),
            Err(e) => Err(self.store_failed(&e)),
        }
    }

    /// With `--drop-removed` the plan comes before any lock, and the run removes the months that the plan named: the rows
    /// of a month that a prune removes after it stay.
    fn statistics(&self, name: &'static str, args: &RebuildArgs) -> Result<RebuildDoc, u8> {
        let job = Job {
            store: &self.store,
            postgres_url: &self.postgres_url,
            disk_free_min: self.file.disk_free_min,
            turns: None,
        };
        let mut started = Instant::now();
        let mut leaving = Leaving::default();
        if args.drop_removed {
            // No handler of Ctrl-C yet: before the answer a person ends the process, and nothing was changed.
            leaving = self
                .runtime
                .block_on(statistics::leaving(job, name))
                .map_err(|e| self.failed(&e))?;
            if args.dry_run {
                return Ok(RebuildDoc {
                    dry_run: true,
                    drop: Some(dropped(&leaving)),
                    ..self.doc(started, Vec::new())
                });
            }
            self.agreed(&leaving, args)
                .map_err(|failure| failure.print(self.out))?;
            started = Instant::now();
        } else {
            let lost = self
                .runtime
                .block_on(statistics::uncounted(job, name))
                .map_err(|e| self.failed(&e))?;
            if !lost.is_empty() {
                self.out.step(|style| {
                    let months = runs(&labels(lost));
                    let text = format!("removed months that {name} will count no more: {months}");
                    sentence(&text, style)
                });
            }
            let needs = self
                .runtime
                .block_on(statistics::depends_on(job, name))
                .map_err(|e| self.failed(&e))?;
            if let Some(needs) = needs {
                self.out.step(|style| sentence(&others(needs), style));
            }
        }
        let progress = Mutex::new(Progress::default());
        let tell = |said: Said| self.said(said, &progress);
        let k = slice_rows(self.file.clickhouse_share);
        let ran = self.runtime.block_on(async {
            let now = clock::now();
            let work = statistics::asked(job, name, &leaving.months, now, k, &tell);
            Box::pin(interrupt::until(interrupt::ctrl_c(), work)).await
        });
        let progress = progress
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        match ran {
            Some(Ok(Some((ended, rows)))) => Ok(RebuildDoc {
                statistics: Some(Statistics {
                    epoch: epoch(ended.epoch),
                    insert_day: day(ended.day),
                    rows,
                    not_counted: labels(ended.not_counted),
                }),
                drop: args.drop_removed.then(|| dropped(&leaving)),
                ..self.doc(started, progress.months)
            }),
            Some(Ok(None)) => Err(self.busy()),
            Some(Err(e)) => Err(self.failed(&e)),
            None => {
                let flag = if args.drop_removed {
                    " --drop-removed"
                } else {
                    ""
                };
                let done = stopped(self.table, &progress, !leaving.months.is_empty());
                Err(self.interrupted(done, flag))
            }
        }
    }

    /// Prints the plan of `--drop-removed` and asks for the table name on a terminal; in a script `--confirm` names it.
    /// With no removed month there is nothing to agree to.
    fn agreed(&self, leaving: &Leaving, args: &RebuildArgs) -> Result<(), Failure> {
        let name = self.table.name();
        let plan = |style: &Style| plan_text(name, &dropped(leaving), style);
        if leaving.months.is_empty() {
            self.out.step(plan);
            return Ok(());
        }
        confirmed(name, |action| {
            match action.confirm(args.confirm.as_deref()) {
                Ok(Confirm::Ask) => action.ask(self.out, plan),
                given => {
                    self.out.step(plan);
                    given.map(|_| ())
                }
            }
        })
    }

    /// The line of each step of a statistics table.
    fn said(&self, said: Said, progress: &Mutex<Progress>) {
        let mut progress = progress.lock().unwrap_or_else(PoisonError::into_inner);
        let name = self.table.name();
        self.out.step(|style| match said {
            Said::InPlace | Said::Ended => String::new(),
            Said::Waits => {
                "waits: the daily job, a removal of months, another rebuild or migrate runs now\n"
                    .to_owned()
            }
            Said::MapLoaded { version, changes } => {
                format!("relay map{DOT}version {version} loaded{DOT}changes: {changes}\n")
            }
            Said::Begins {
                epoch: e,
                day: d,
                months,
            } => {
                let line = first_line(name, Some((epoch(e), &day(d), months)));
                line + &plan::stop(&stop(self.table), style)
            }
            Said::Month { month, took } => month_line(&label(month), millis(took), style),
            Said::Again => {
                "a prune removed months of the record meanwhile: every month is read again\n"
                    .to_owned()
            }
        });
        match said {
            Said::Begins { .. } => progress.stage = Stage::Began,
            Said::InPlace => progress.stage = Stage::InPlace,
            Said::Ended => progress.stage = Stage::Ended,
            Said::Month { month, took } => progress.months.push(Month {
                month: label(month),
                took_s: seconds(millis(took)),
            }),
            Said::Again => progress.months.clear(),
            Said::Waits | Said::MapLoaded { .. } => {}
        }
    }

    fn doc(&self, started: Instant, months: Vec<Month>) -> RebuildDoc {
        RebuildDoc {
            format: RebuildFormat::V1,
            ok: true,
            dry_run: false,
            stop: stop(self.table),
            table: self.table.name().to_owned(),
            statistics: None,
            drop: None,
            months,
            elapsed_s: seconds(millis(started.elapsed())),
        }
    }

    fn busy(&self) -> u8 {
        let table = self.table.name();
        Failure::new(
            Class::Runtime,
            ProblemType::RebuildRunning,
            format!("a rebuild of {table} runs in another process"),
            format!("another process holds the job lock rebuild:{table}; this run changed nothing"),
            vec!["wait for it to end, then bigbrotr status".into()],
        )
        .print(self.out)
    }

    fn interrupted(&self, done: String, flag: &str) -> u8 {
        let table = self.table.name();
        self.store_failed(&Error::Interrupted {
            done,
            fix: format!("bigbrotr rebuild {table}{flag}: it starts the table again"),
        })
    }

    fn store_failed(&self, e: &Error) -> u8 {
        Failure::store(e).print(self.out)
    }

    fn failed(&self, e: &bigbrotr_jobs::Error) -> u8 {
        use bigbrotr_jobs::Error as Jobs;
        let table = self.table.name();
        let title = format!("{table} cannot be rebuilt now");
        match e {
            Jobs::Store(e) => return self.store_failed(e),
            // maintain writes it, and no command does.
            Jobs::NotBuilt { table: of } if of == "relay_health_day" => Failure::usage(
                title,
                format!(
                    "{table} is made from {of}, which has no day yet: the role maintain writes each ended day of the \
                     census, from 00:15 UTC on; nothing was changed"
                ),
                vec![format!(
                    "start the role maintain, wait for its first day, then bigbrotr rebuild {table}"
                )],
            ),
            Jobs::NotBuilt { table: of } => Failure::usage(
                title,
                format!("{table} is made from {of}, which has no rebuild that ended"),
                vec![format!("bigbrotr rebuild {of}")],
            ),
            Jobs::NoClosedDay => Failure::usage(
                title,
                "a rebuild reads the record up to the last closed insert day, and no day is closed yet: the first one \
                 closes after 00:00 UTC; nothing was changed"
                    .into(),
                vec![format!("wait for 00:00 UTC, then bigbrotr rebuild {table}")],
            ),
            Jobs::NoRound => Failure::usage(
                title,
                format!(
                    "{table} is of the days of the census, and no round has finished after the end of its day yet: a day \
                     ends for the census with the round that is open at 00:00 UTC; nothing was changed"
                ),
                vec![format!(
                    "start the role census, wait for its first round after 00:00 UTC, then bigbrotr rebuild {table}"
                )],
            ),
            Jobs::Waits { .. } => Failure::new(
                Class::Runtime,
                ProblemType::RebuildRunning,
                title,
                e.to_string(),
                vec![format!("wait for it to end, then bigbrotr rebuild {table}")],
            ),
            e => Failure::internal(format!("the rebuild of {table} failed"), e.to_string()),
        }
        .print(self.out)
    }
}

/// K, the rows of one slice: the memory of a job, a third of the ClickHouse share, at 400 B for each row
/// (docs/spec/statistics.md#limits).
pub(crate) fn slice_rows(clickhouse_share: u64) -> u64 {
    clickhouse_share / 3 / 400
}

/// The `stop` of a rebuild. A locator is emptied first and filled in place (docs/spec/statistics.md#rebuild,
/// "Locators"), so a stopped one answers as a running one.
pub(crate) fn stop(table: Table) -> Stop {
    Stop::safe(match table {
        Table::Statistics(_) => {
            "the old table answers until the last step; the same command starts the table again"
        }
        Table::Monthly(_) => {
            "the old rows of a month answer until its new ones are made; the same command starts the table again"
        }
        Table::Locator(_) => {
            "the same command, or maintain, starts the table again; until it ends, a read can miss a stored event"
        }
    })
}

/// What a stopped rebuild of a statistics table leaves. `drops`: it takes removed months out.
fn stopped(table: Table, progress: &Progress, drops: bool) -> String {
    let name = table.name();
    let months = match progress.months.len() {
        1 => "after 1 month".to_owned(),
        n => format!("after {n} months"),
    };
    let (at, left) = match (progress.stage, table) {
        (Stage::NotBegun, _) => ("before it began", "the table was not changed"),
        (Stage::Began, Table::Monthly(_)) => (
            months.as_str(),
            "those have their new rows, and the other months their old ones",
        ),
        (Stage::Began, _) if COUNTS.iter().any(|count| count.table == name) => (
            months.as_str(),
            "maintain counts the rest of them, and the numbers of before answer until it is done",
        ),
        (Stage::Began, _) => (
            months.as_str(),
            "the old table answers, as rebuilding, until a rebuild of it ends",
        ),
        (Stage::InPlace, Table::Monthly(_)) => (
            "at its last step",
            "every month has its new rows, and removed months of the plan can be gone",
        ),
        (Stage::InPlace, _) if drops => (
            "at its last step",
            "the new table is in place, without the removed months of the plan, and answers, as rebuilding, until a \
             rebuild of it ends",
        ),
        (Stage::InPlace, _) => (
            "at its last step",
            "the new table is in place and answers, as rebuilding, until a rebuild of it ends",
        ),
        (Stage::Ended, _) => (
            "when it had ended",
            "the table is whole, and only the count of its rows is missing",
        ),
    };
    format!("rebuild {name} stopped {at}: {left}")
}

/// What a rebuild can do to the rows of the months that stay, which need `what` (`Dropped::depends_on`).
fn others(what: &str) -> String {
    format!(
        "rows of other months can go or change too: a row needs {what}, which can be in a removed month"
    )
}

fn dropped(leaving: &Leaving) -> Dropped {
    let names = |tables: &[&str]| tables.iter().map(|&name| name.to_owned()).collect();
    Dropped {
        months: labels(leaving.months.clone()),
        rows: leaving.rows,
        tables: names(&leaving.tables),
        not_counted: labels(leaving.uncounted.clone()),
        made_from: names(&leaving.made_from),
        depends_on: leaving.depends_on.map(str::to_owned),
    }
}

fn epoch(epoch: i32) -> u32 {
    u32::try_from(epoch).unwrap_or(0)
}

fn day(day: i32) -> String {
    Date::from_days(day.into()).to_string()
}

fn millis(took: Duration) -> u64 {
    u64::try_from(took.as_millis()).unwrap_or(u64::MAX)
}

/// The partition values of the time before 2020 and of that from 2040 (docs/spec/data.md#conventions).
const BEFORE_2020: u32 = Partition::BEFORE_2020.value();
const FROM_2040: u32 = Partition::FROM_2040.value();

/// The place of a partition value among the months: the partition from 2040 is the last, though its value is 1.
fn oldest(month: u32) -> u32 {
    if month == FROM_2040 { u32::MAX } else { month }
}

fn label(month: u32) -> String {
    match month {
        BEFORE_2020 => "before 2020".to_owned(),
        FROM_2040 => "from 2040".to_owned(),
        _ => format!("{:04}-{:02}", month / 100, month % 100),
    }
}

/// The names of `months`, the oldest first.
fn labels(mut months: Vec<u32>) -> Vec<String> {
    months.sort_unstable_by_key(|&month| oldest(month));
    months.into_iter().map(label).collect()
}

/// Milliseconds as seconds for a document (docs/spec/cli.md#output, durations in `_s`).
fn seconds(ms: u64) -> f64 {
    Duration::from_millis(ms).as_secs_f64()
}

/// The line before the first month: what the table is built from and, for a statistics table, its new epoch, the day up
/// to which, and the count of months; `None`: it is made in one step.
pub(crate) fn first_line(table: &str, statistics: Option<(u32, &str, Option<usize>)>) -> String {
    let Some((epoch, day, months)) = statistics else {
        return format!("{table}{DOT}from events, one created_at month at a time\n");
    };
    let months = match months {
        None => "in one step".to_owned(),
        Some(1) => "1 month".to_owned(),
        Some(n) => format!("{n} months"),
    };
    format!(
        "{table}{DOT}version {} → {epoch}{DOT}up to insert day {day}{DOT}{months}\n",
        epoch.saturating_sub(1)
    )
}

/// `before 2020 → 2020-03, 2024-11`: the partitions `months`, those in a row as one run.
pub(crate) fn month_runs(months: &[u32]) -> String {
    runs(&labels(months.to_vec()))
}

/// The line of one month: on a terminal `  ✓ 2023-01      1.2 s`, as wide as `before 2020`; in a pipe
/// `2023-01\tok\t1.2`.
pub(crate) fn month_line(month: &str, ms: u64, style: &Style) -> String {
    if style.tty {
        format!("  {} {month:<11}  {}\n", style.ok(), span(ms))
    } else {
        format!("{month}\t{}\t{}\n", style.ok(), seconds(ms))
    }
}

/// The names `months`, the oldest first, with each run of months in a row as `2026-09 → 2026-11`.
fn runs(months: &[String]) -> String {
    let next = |name: &str| match name {
        "before 2020" => Some("2020-01".to_owned()),
        "2039-12" => Some("from 2040".to_owned()),
        _ => {
            let (year, month) = name.split_once('-')?;
            let (year, month): (u32, u32) = (year.parse().ok()?, month.parse().ok()?);
            Some(format!("{:04}-{:02}", year + month / 12, month % 12 + 1))
        }
    };
    let mut runs: Vec<(&str, &str)> = Vec::new();
    for month in months {
        match runs.last_mut() {
            Some((_, last)) if next(last).as_ref() == Some(month) => *last = month,
            _ => runs.push((month, month)),
        }
    }
    let runs: Vec<String> = runs
        .into_iter()
        .map(|(first, last)| {
            if first == last {
                first.to_owned()
            } else {
                format!("{first} → {last}")
            }
        })
        .collect();
    runs.join(", ")
}

/// `text` in lines of a terminal, and as one line in a pipe.
fn sentence(text: &str, style: &Style) -> String {
    if style.tty {
        words(text, 80).join("\n") + "\n"
    } else {
        format!("{text}\n")
    }
}

/// `a`, `a and b`, `a, b and c`.
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The plan of `--drop-removed` (docs/spec/cli.md#rebuild): the table, each month, its rows, the tables that lose them
/// with it, and that they go for good, or which table still has them. A plan with no month asks nothing, and says what the
/// run counts.
pub(crate) fn plan_text(table: &str, drop: &Dropped, style: &Style) -> String {
    const FOR_GOOD: &str =
        "these numbers cannot be computed again: the record rows of these months are gone";
    if drop.months.is_empty() {
        let no_month = format!("{table} has no month in its rows");
        let text = if !drop.not_counted.is_empty() {
            format!(
                "{no_month}: every rebuild counts the record as it is, without the removed months {}, and what it \
                 counted of them cannot be computed again",
                runs(&drop.not_counted)
            )
        } else if !drop.made_from.is_empty() {
            let from = list(&drop.made_from);
            let hold = if drop.made_from.len() == 1 {
                "holds"
            } else {
                "hold"
            };
            format!("{no_month}: it counts what {from} {hold} now")
        } else {
            format!("no removed month in {table}: nothing to drop")
        };
        let more = drop.depends_on.as_deref().map(others);
        let more = more.map_or_else(String::new, |text| sentence(&text, style));
        return sentence(&text, style) + &more;
    }
    let with = match drop.tables.as_slice() {
        [] => None,
        [one] => Some(format!(
            "{one} goes with {table}: it loses these months too, when it is counted again"
        )),
        tables => Some(format!(
            "{} go with {table}: they lose these months too, when they are counted again",
            list(tables)
        )),
    };
    let last = if drop.made_from.is_empty() {
        FOR_GOOD.to_owned()
    } else {
        let from = list(&drop.made_from);
        format!("these months are still in {from}: a later run of {table} counts them again")
    };
    let others = drop.depends_on.as_deref().map(others);
    let mut s = String::new();
    if !style.tty {
        let (months, rows) = (drop.months.join(","), drop.rows);
        let _ = writeln!(s, "plan\tdrop\t{table}\t{months}\t{rows}");
        for text in with.iter().chain([&last]).chain(&others) {
            let _ = writeln!(s, "{text}");
        }
        return s;
    }
    let n = drop.months.len();
    let what = format!(
        "drop {n} month{} of {table}{DOT}{} row{}{DOT}{}",
        if n == 1 { "" } else { "s" },
        thousands(drop.rows),
        if drop.rows == 1 { "" } else { "s" },
        runs(&drop.months)
    );
    let texts = [
        Some(what.as_str()),
        with.as_deref(),
        Some(last.as_str()),
        others.as_deref(),
    ];
    let lines = texts.into_iter().flatten().flat_map(|text| words(text, 71));
    for (i, line) in lines.enumerate() {
        let _ = writeln!(s, "{:<9}{line}", if i == 0 { "plan" } else { "" });
    }
    s
}

/// The last lines: the table, its rows or its months, the time of the whole run, the removed months that it counts no
/// more, and the day of the next daily job. A pipe has one line with the same columns for both kinds of table, then the
/// three of a statistics table. With `--dry-run`, the plan.
pub(crate) fn rebuilt_text(doc: &RebuildDoc, style: &Style) -> String {
    let RebuildDoc { table, months, .. } = doc;
    if let Some(drop) = doc.drop.as_ref().filter(|_| doc.dry_run) {
        return plan_text(table, drop, style) + "dry run: nothing was changed\n";
    }
    let months = months.len();
    let not_counted = doc.statistics.as_ref().map(|of| &of.not_counted);
    let not_counted = not_counted.filter(|months| !months.is_empty());
    let mut s = String::new();
    if !style.tty {
        let _ = write!(s, "{table}\trebuilt\t{months}\t{}", doc.elapsed_s);
        if let Some(of) = &doc.statistics {
            let _ = write!(s, "\t{}\t{}\t{}", of.epoch, of.insert_day, of.rows);
        }
        s.push('\n');
        if let Some(months) = not_counted {
            let _ = writeln!(s, "not counted\t{}", months.join(","));
        }
        return s;
    }
    let ms = u64::try_from(Duration::from_secs_f64(doc.elapsed_s).as_millis()).unwrap_or(u64::MAX);
    let size = doc.statistics.as_ref().map_or_else(
        || format!("{months} months"),
        |of| format!("{} rows", thousands(of.rows)),
    );
    let _ = writeln!(
        s,
        "{} {table} rebuilt{DOT}{size}{DOT}{}",
        style.ok(),
        span(ms)
    );
    if let Some(months) = not_counted {
        let text = format!("removed months that it counts no more: {}", runs(months));
        s.push_str(&sentence(&text, style));
    }
    if let Some(day) = doc.statistics.as_ref().and_then(next_day) {
        let _ = writeln!(s, "daily job continues at {day}");
    }
    s
}

/// The insert day after the last one in the table.
fn next_day(of: &Statistics) -> Option<Date> {
    Some(Date::from_days(Date::parse_day(&of.insert_day)?.days() + 1))
}
