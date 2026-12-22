//! `bigbrotr rebuild <table>`: one derived table built again in the foreground (docs/spec/cli.md#rebuild). This build
//! rebuilds a locator; a statistics table brings the `statistics` of the document (v0.4).

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_store::ops::rebuild::{self, MonthDone, Rebuild};
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Class, Failure, Global, Out, RebuildArgs, Style};
use crate::config;
use crate::date::Date;
use crate::render::form::{DOT, span, thousands};
use crate::render::plan;

/// `bigbrotr.maintain.rebuild/1`: a rebuild that ended (docs/spec/cli.md#rebuild).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RebuildDoc {
    pub(crate) format: RebuildFormat,
    pub(crate) ok: bool,
    /// Whether a person may stop the run, and what a stop leaves.
    pub(crate) stop: Stop,
    /// The table built again.
    pub(crate) table: String,
    /// `null` for a locator, which has no epoch and no insert-day limit.
    pub(crate) statistics: Option<Statistics>,
    /// The months of the record read into the table, oldest first: `YYYY-MM`, `before 2020` or `from 2040`.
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
    /// The last closed insert day at the start, `YYYY-MM-DD`: the last one in the table. The daily job goes on after
    /// it.
    pub(crate) insert_day: String,
    pub(crate) rows: u64,
}

/// One month of a rebuild.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Month {
    pub(crate) month: String,
    /// The inserts of the month, without the wait for the governor before it.
    pub(crate) took_s: f64,
}

/// The table name first, then the file, then the engines. `ops::rebuild::run` takes the job lock `rebuild:<table>` and
/// waits for the governor before each month; a line per month as it ends, then the last line. With collect stopped the
/// wait is a governor tick of its own under `disk_free_min` of the file of `-c`, so without that value the command is
/// refused. `--drop-removed` changes only a statistics table: a locator is built from the record as it is.
pub(crate) fn command(args: &RebuildArgs, global: &Global, out: &Out) -> u8 {
    let table = args.table.as_str();
    // The name first, so a record table or an unknown name reaches no engine and changes nothing.
    let tbl = match rebuild::locator(table) {
        Ok(tbl) => tbl,
        Err(reason) => {
            return Failure::usage(
                format!("{table} cannot be rebuilt"),
                format!("{reason}; nothing was changed"),
                vec!["bigbrotr rebuild id_index".into()],
            )
            .print(out);
        }
    };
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
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let started = Instant::now();
    let stop = stop(None);
    out.step(|style| first_line(table, None) + &plan::stop(&stop, style));
    let mut months = 0;
    let ran = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let mut month = |m: &MonthDone| {
            months += 1;
            out.step(|style| month_line(&m.month, m.ms, style));
        };
        let work = rebuild::run(&store, tbl, file.disk_free_min, &mut month);
        interrupt::until(interrupt::ctrl_c(), work)
            .await
            .transpose()
    });
    let ran = ran.and_then(|ended| {
        ended.ok_or_else(|| Error::Interrupted {
            done: format!(
                "rebuild {table} stopped: {months} month{} in the table; until a rebuild of it ends, a read can miss a \
                 stored event",
                if months == 1 { " is" } else { "s are" }
            ),
            fix: format!("bigbrotr rebuild {table}: it starts the table again"),
        })
    });
    match ran {
        Ok(Rebuild::Done(done)) => {
            let doc = RebuildDoc {
                format: RebuildFormat::V1,
                ok: true,
                stop,
                table: done.table,
                statistics: None,
                months: done
                    .months
                    .into_iter()
                    .map(|m| Month {
                        month: m.month,
                        took_s: seconds(m.ms),
                    })
                    .collect(),
                elapsed_s: seconds(
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                ),
            };
            out.document(&doc, |style| rebuilt_text(&doc, style))
        }
        Ok(Rebuild::Busy) => Failure::new(
            Class::Runtime,
            ProblemType::RebuildRunning,
            format!("a rebuild of {table} runs in another process"),
            format!("another process holds the job lock rebuild:{table}; this run changed nothing"),
            vec!["wait for it to end, then bigbrotr status".into()],
        )
        .print(out),
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// The `stop` of a rebuild. A statistics table is built beside the old one; a locator is emptied first and filled in
/// place (docs/spec/statistics.md#rebuild, "Locators"), so a stopped one answers as a running one.
pub(crate) fn stop(statistics: Option<&Statistics>) -> Stop {
    Stop::safe(match statistics {
        Some(_) => {
            "the old table answers until the last step; the same command starts the table again"
        }
        None => {
            "the same command starts the table again; until it ends, a read can miss a stored event"
        }
    })
}

/// Milliseconds as seconds for a document (docs/spec/cli.md#output, durations in `_s`).
fn seconds(ms: u64) -> f64 {
    Duration::from_millis(ms).as_secs_f64()
}

/// The line before the first month: what the table is built from and, for a statistics table, up to which day.
pub(crate) fn first_line(table: &str, statistics: Option<(&Statistics, usize)>) -> String {
    match statistics {
        None => format!("{table}{DOT}from events, one created_at month at a time\n"),
        Some((s, months)) => format!(
            "{table}{DOT}epoch {} → {}{DOT}up to insert day {}{DOT}{months} months\n",
            s.epoch.saturating_sub(1),
            s.epoch,
            s.insert_day
        ),
    }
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

/// The last lines: the table, its rows or its months, the time of the whole run, and the day of the next daily job. A
/// pipe has one line with the same columns for both kinds of table, then the three of a statistics table.
pub(crate) fn rebuilt_text(doc: &RebuildDoc, style: &Style) -> String {
    let RebuildDoc { table, months, .. } = doc;
    let months = months.len();
    let mut s = String::new();
    if !style.tty {
        let _ = write!(s, "{table}\trebuilt\t{months}\t{}", doc.elapsed_s);
        if let Some(of) = &doc.statistics {
            let _ = write!(s, "\t{}\t{}\t{}", of.epoch, of.insert_day, of.rows);
        }
        s.push('\n');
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
    if let Some(day) = doc.statistics.as_ref().and_then(next_day) {
        let _ = writeln!(s, "daily job continues at {day}");
    }
    s
}

/// The insert day after the last one in the table.
fn next_day(of: &Statistics) -> Option<Date> {
    Some(Date::from_days(Date::parse_day(&of.insert_day)?.days() + 1))
}
