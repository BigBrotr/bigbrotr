//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first tick, it finishes each prune or
//! keep action that stopped in the middle (docs/spec/data.md#prune-restart); then it runs its 10 s tick (`tick`). And
//! `maintain rebuild <table>`, one derived table built again in the foreground (docs/spec/cli.md#rebuild).

mod tick;

use std::fmt::Write as _;
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::rebuild::{self, MonthDone, Rebuild};
use bigbrotr_store::ops::{prune, repair};
use bigbrotr_store::pg::rows::role_status::State;
use bigbrotr_store::{Error, Store};
use schemars::JsonSchema;
use serde::Serialize;

use crate::alerts::Previous;
use crate::alerts::notify::{self, Courier, Targets};
use crate::cli::{Class, Failure, Global, Out, Style};
use crate::collect::{Signals, Stopped};
use crate::render::form::{DOT, span};
use crate::{config, date};
use tick::Maintain;

/// The tick of maintain, as the tick of every role (docs/spec/code.md#roles).
const TICK: Duration = Duration::from_secs(10);

/// The role: the targets of the alerts and the configuration first, so a broken secret file or `bigbrotr.toml`
/// stops it with exit 2 before any engine is asked (docs/spec/security.md#secrets); then the start, and one tick
/// every 10 s until a signal. A clean stop writes the status row `stopped`: the operator stopped maintain, so
/// `RoleDown` does not judge it (docs/spec/flow.md#alerts).
pub(crate) fn role(global: &Global, out: &Out) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    if let Err(why) = Targets::load(env) {
        return Failure::config(
            "maintain does not start: an alert target file breaks a file rule".into(),
            why,
            vec!["bigbrotr config check".into()],
        )
        .print(out);
    }
    let checked = config::check(
        &global.config,
        date::Date::today(),
        config::seeds::Seeds::load(),
    );
    let Some((config, derived)) = checked.valid.or(checked.unbuilt) else {
        return Failure::config(
            format!(
                "{} has an error, so maintain does not start",
                global.config.display()
            ),
            checked
                .errors
                .first()
                .map_or_else(String::new, |f| f.message.clone()),
            vec![format!(
                "bigbrotr config check -c {}",
                global.config.display()
            )],
        )
        .print(out);
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    // `init` writes the name of the install folder; a hand-made `.env` without it still names the installation.
    let instance = config
        .identity
        .name
        .clone()
        .or_else(|| env("BIGBROTR_INSTANCE").filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "bigbrotr".to_owned());
    // The switch of the posts: maintain reads both target files under the file rules above, so a broken file stops it
    // with exit 2, but it posts nothing to them until it keeps the alert state in `alert_state` (#2042). With the
    // state in memory only, a restart loses a `resolved` post, posts a `firing` again with a new `since`, and a
    // maintain in a crash loop would feed the heartbeat. The tests drive the courier with targets.
    let courier = match Courier::new(Targets::default(), instance, notify::ANSWER_WITHIN) {
        Ok(c) => c,
        Err(why) => {
            return Failure::internal("the TLS of the alert targets does not start".into(), why)
                .print(out);
        }
    };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let coordination = Coordination::connect(&pg).await?;
        start(&store).await?;
        Ok::<_, Error>((store, coordination))
    });
    let (store, coordination) = match started {
        Ok(s) => s,
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    };
    let listed = match &config.relays {
        config::Relays::Discovered => None,
        config::Relays::Listed(urls) => Some(urls.iter().map(|u| u.as_str().to_owned()).collect()),
    };
    let boot_id = match repair::boot_id() {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(error = %e, "this host gives no boot id: the repair check does not run");
            None
        }
    };
    let mut m = Maintain {
        store: &store,
        coordination,
        derived,
        listed,
        target: env("BIGBROTR_BACKUP_URL").is_some_and(|v| !v.trim().is_empty()),
        disk_free_min: config.disk_free_min.of_store(),
        boot_id,
        since: SystemTime::now(),
        previous: Previous::default(),
        courier,
        lock: None,
        lock_wait: tick::LOCK_WAIT,
    };
    runtime.block_on(async {
        let mut signals = match Signals::new() {
            Ok(s) => s,
            Err(e) => {
                return Failure::internal("a signal handler does not start".into(), e.to_string())
                    .print(out);
            }
        };
        tracing::info!("maintain starts");
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let how = loop {
            tokio::select! {
                how = signals.next() => break how,
                _ = every.tick() => {
                    m.tick(SystemTime::now()).await;
                }
            }
        };
        m.status(SystemTime::now(), State::Stopped).await;
        tracing::info!("maintain stopped");
        match how {
            Stopped::Interrupt => 130,
            Stopped::Term => 0,
        }
    })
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
/// line. With collect stopped the wait is a governor tick of its own under `disk_free_min` of the file of `-c`, so
/// without that value the command is refused. `--drop-removed` changes only a statistics table (v0.4): a locator is
/// built from the record as it is, so the flag changes nothing for it.
pub(crate) fn rebuild(table: &str, global: &Global, out: &Out) -> u8 {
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
    let Some(file) = crate::file_of_store(global, config::seeds::Seeds::load()) else {
        return Failure::config(
            "maintain rebuild does not start".into(),
            "maintain rebuild needs disk_free_min of [resources], and the configuration file was not read or did not \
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
    out.step(|_| format!("{table}{DOT}from events, one created_at month at a time\n"));
    let ran = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        rebuild::run(&store, tbl, file.disk_free_min, &mut |m: &MonthDone| {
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
            ProblemType::RebuildRunning,
            format!("a rebuild of {table} runs in another process"),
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
