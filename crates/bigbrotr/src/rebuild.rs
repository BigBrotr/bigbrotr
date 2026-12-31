//! `bigbrotr rebuild <table>`: one locator built again in the foreground, by the store. The tables that the job of a day
//! fills are built again by maintain alone.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::time::Partition;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::rebuild::{self as locators, MonthDone, Rebuild};
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::ops::{Checked, REBUILT};
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::runtime::Runtime;

use crate::cli::{Class, Failure, Global, Out, RebuildArgs, Style};
use crate::config;
use crate::login::User;
use crate::render::form::{DOT, span};
use crate::render::plan;

/// `bigbrotr.maintain.rebuild/1`: a rebuild that ended.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RebuildDoc {
    pub(crate) format: RebuildFormat,
    pub(crate) ok: bool,
    /// Whether a person may stop the run, and what a stop leaves.
    pub(crate) stop: Stop,
    /// The table built again.
    pub(crate) table: String,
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

/// One month of a rebuild.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Month {
    /// The month, `YYYY-MM`.
    pub(crate) month: String,
    /// The inserts of the month, without the wait for the governor before it.
    pub(crate) took_s: f64,
}

/// The locator `name`, or the reason that no rebuild takes it.
fn locator(name: &str) -> Result<Locator, Failure> {
    let found = REBUILT.into_iter().find(|tbl| tbl.as_str() == name);
    found.ok_or_else(|| {
        Failure::usage(
            format!("{name} cannot be rebuilt"),
            format!(
                "a rebuild takes a locator ({}), and never a record table such as events, whose rows only relays give; \
                 nothing was changed",
                REBUILT.map(Locator::as_str).join(", ")
            ),
            vec!["bigbrotr rebuild id_index".into()],
        )
    })
}

/// The table name first, so a record table or an unknown name reaches no engine and changes nothing; then the file, then
/// the engines. A rebuild takes the job lock `rebuild:<table>` and waits for the governor before each month; a line per
/// month as it ends, then the last line. With collect stopped the wait is a governor tick of its own under
/// `disk_free_min` of the file of `-c`, so without that value the command is refused.
pub(crate) fn command(args: &RebuildArgs, global: &Global, out: &Out) -> u8 {
    let tbl = match locator(&args.table) {
        Ok(tbl) => tbl,
        Err(failure) => return failure.print(out),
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
    match run(tbl, &store, &file, &runtime, out) {
        Ok(doc) => out.document(&doc, |style| rebuilt_text(&doc, style)),
        Err(failure) => failure.print(out),
    }
}

fn run(
    tbl: Locator,
    store: &Store,
    file: &Checked,
    runtime: &Runtime,
    out: &Out,
) -> Result<RebuildDoc, Failure> {
    let table = tbl.as_str();
    let started = Instant::now();
    out.step(|style| first_line(table) + &plan::stop(&stop(), style));
    let mut months = 0;
    let ran = runtime.block_on(async {
        let mut month = |m: &MonthDone| {
            months += 1;
            out.step(|style| month_line(&m.month, m.ms, style));
        };
        let work = locators::run(store, tbl, file.disk_free_min, &mut month);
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
            Ok(RebuildDoc {
                format: RebuildFormat::V1,
                ok: true,
                stop: stop(),
                table: table.to_owned(),
                months: months.collect(),
                elapsed_s: started.elapsed().as_secs_f64(),
            })
        }
        // A run of a person takes no turns, so it waits at the history guard and never ends there.
        Ok(Some(Rebuild::Busy | Rebuild::HistoryGuard)) => Err(Failure::new(
            Class::Runtime,
            ProblemType::RebuildRunning,
            format!("a rebuild of {table} runs in another process"),
            format!("another process holds the job lock rebuild:{table}; this run changed nothing"),
            vec!["wait for it to end, then bigbrotr status".into()],
        )),
        Ok(None) => Err(Failure::store(&Error::Interrupted {
            done: format!(
                "rebuild {table} stopped: {months} month{} in the table; until a rebuild of it ends, a read can miss a \
                 stored event",
                if months == 1 { " is" } else { "s are" }
            ),
            fix: format!("bigbrotr rebuild {table}: it starts the table again"),
        })),
        Err(e) => Err(Failure::store(&e)),
    }
}

/// K, the rows of one slice: the memory of a job, a third of the ClickHouse share, at 400 B for each row
/// (docs/spec/statistics.md#limits).
pub(crate) fn slice_rows(clickhouse_share: u64) -> u64 {
    clickhouse_share / 3 / 400
}

/// The `stop` of a rebuild: a locator is emptied first and filled in place, so a stopped one answers as a running one.
pub(crate) fn stop() -> Stop {
    Stop::safe(
        "the same command, or maintain, starts the table again; until it ends, a read can miss a stored event",
    )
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

/// The line before the first month: what the table is built from.
pub(crate) fn first_line(table: &str) -> String {
    format!("{table}{DOT}from events, one created_at month at a time\n")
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

/// The last line: the table, its months and the time of the whole run.
pub(crate) fn rebuilt_text(doc: &RebuildDoc, style: &Style) -> String {
    let RebuildDoc { table, months, .. } = doc;
    let months = months.len();
    let mut s = String::new();
    if !style.tty {
        let _ = writeln!(s, "{table}\trebuilt\t{months}\t{}", doc.elapsed_s);
        return s;
    }
    let ms = u64::try_from(Duration::from_secs_f64(doc.elapsed_s).as_millis()).unwrap_or(u64::MAX);
    let _ = writeln!(
        s,
        "{} {table} rebuilt{DOT}{months} months{DOT}{}",
        style.ok(),
        span(ms)
    );
    s
}
