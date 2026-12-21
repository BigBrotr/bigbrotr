//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first job, it finishes each prune or keep
//! action that stopped in the middle (docs/spec/data.md#prune-restart); its jobs are the work of #625. And `maintain
//! rebuild <table>`, one derived table built again in the foreground (docs/spec/cli.md#rebuild).

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use bigbrotr_store::ops::prune;
use bigbrotr_store::ops::rebuild::{self, MonthDone, Rebuild};
use bigbrotr_store::{Error, Store};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Class, Failure, Out, Style};
use crate::render::form::{DOT, span};

pub(crate) fn role(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        start(&store).await
    });
    match started {
        Ok(()) => Failure::new(
            Class::Runtime,
            "unbuilt",
            "bigbrotr maintain runs only its start in this build".into(),
            501,
            "it finished every prune that had stopped in the middle; its jobs are not in this build yet".into(),
            vec!["bigbrotr --version".into()],
        )
        .print(out),
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// The work before the first job: each `running` action of `prune_log` runs its next steps to `done`. An action that
/// still runs in another process is that process's to end, so maintain goes on.
pub(crate) async fn start(store: &Store) -> Result<(), Error> {
    match prune::finish_running(store).await {
        Ok(_) => Ok(()),
        Err(Error::PruneRunning { .. }) => {
            tracing::info!("a prune runs in another process: maintain leaves it to that process");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// `bigbrotr.maintain.rebuild/1`: a rebuild that ended (docs/spec/cli.md#rebuild).
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RebuildDoc {
    format: RebuildFormat,
    ok: bool,
    /// The table built again: a locator in this build.
    table: String,
    /// The months of `events` read into the table, oldest first: `YYYY-MM`, `before 2020` or `from 2040`.
    months: Vec<Month>,
    /// The whole run, the waits for the governor between months included.
    elapsed_s: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
enum RebuildFormat {
    #[serde(rename = "bigbrotr.maintain.rebuild/1")]
    V1,
}

/// One month of a rebuild.
#[derive(Debug, Serialize, JsonSchema)]
struct Month {
    month: String,
    /// The insert of the month, without the wait for the governor before it.
    took_s: f64,
}

/// `bigbrotr maintain rebuild <table>`: a locator built again from `events` by `ops::rebuild::run`, which takes the job
/// lock `rebuild:<table>` and waits for the governor before each month; a line per month as it ends, then the last
/// line. `--drop-removed` changes only a statistics table (v0.4): a locator is built from the record as it is, so the
/// flag changes nothing for it.
pub(crate) fn rebuild(table: &str, out: &Out) -> u8 {
    // The name first, so a record table or an unknown name reaches no engine and changes nothing.
    let tbl = match rebuild::locator(table) {
        Ok(tbl) => tbl,
        Err(reason) => {
            return Failure::usage(
                format!("{table} cannot be rebuilt"),
                format!("{reason}; nothing was changed"),
                vec!["bigbrotr maintain rebuild id_index".into()],
            )
            .print(out);
        }
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let started = Instant::now();
    out.step(|_| format!("{table}{DOT}from events, one created_at month at a time\n"));
    let ran = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        rebuild::run(&store, tbl, &mut |m: &MonthDone| {
            out.step(|style| month_line(&m.month, m.ms, style));
        })
        .await
    });
    match ran {
        Ok(Rebuild::Done(done)) => {
            let doc = RebuildDoc {
                format: RebuildFormat::V1,
                ok: true,
                table: done.table,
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
            "rebuild-running",
            format!("a rebuild of {table} runs in another process"),
            409,
            format!("another process holds the job lock rebuild:{table}; this run changed nothing"),
            vec!["wait for it to end, then bigbrotr status".into()],
        )
        .print(out),
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// Milliseconds as seconds for a document (docs/spec/cli.md#output, durations in `_s`).
fn seconds(ms: u64) -> f64 {
    Duration::from_millis(ms).as_secs_f64()
}

/// The line of one month: on a terminal `  2023-01 ✓  1.2 s`, in a pipe `2023-01\tok\t1.2`.
fn month_line(month: &str, ms: u64, style: &Style) -> String {
    if style.tty {
        format!("  {month} {}  {}\n", style.ok(), span(ms))
    } else {
        format!("{month}\t{}\t{}\n", style.ok(), seconds(ms))
    }
}

/// The last line: the table, the months and the time of the whole run.
fn rebuilt_text(doc: &RebuildDoc, style: &Style) -> String {
    let mut s = String::new();
    let ms = u64::try_from(Duration::from_secs_f64(doc.elapsed_s).as_millis()).unwrap_or(u64::MAX);
    let _ = if style.tty {
        writeln!(
            s,
            "{} rebuilt{DOT}{} months{DOT}{}",
            doc.table,
            doc.months.len(),
            span(ms)
        )
    } else {
        writeln!(
            s,
            "{}\trebuilt\t{}\t{}",
            doc.table,
            doc.months.len(),
            doc.elapsed_s
        )
    };
    s
}
