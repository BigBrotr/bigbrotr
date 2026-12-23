//! The steps of the day job: one table each, in the order of docs/spec/statistics.md#day-job. A new table is an entry
//! of `STEPS` and its SQL files.

use bigbrotr_core::url::canonical;
use bigbrotr_store::pg::rows::derived::State;
use clickhouse::Row;
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::stats::run::{self, Job, Params, Session, place};
use crate::stats::sql;

/// How the rows of `<table>_next` go in place (docs/spec/statistics.md#in-place).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The rows of the day are added. The same rows added again change no answer of the table.
    Attach,
    /// The rows of the day are added to a `sum` table, once (docs/spec/statistics.md#sum-once).
    Once,
    /// A fresh copy replaces the table.
    Whole,
}

/// What writes the rows of a step into `<table>_next`. A name is a file of `crates/jobs/sql/`.
#[derive(Clone, Copy, Debug)]
enum Fill {
    /// One statement for the insert days.
    File(&'static str),
    /// One statement per period: `{period}` is `day`, `week` and `month`.
    Periods(&'static str),
    /// One statement per class of `relay_list_stats`: `{class}`.
    Classes(&'static str),
    /// One statement per first byte `{c}` of the authors with a current version of `kind`.
    Chunks { kind: u16, file: &'static str },
    /// `relay_list`: the chunks of the authors with a current kind 10002, through the URL rules.
    RelayList,
    /// `write_relay_span`: every kind 10002 version, by the first byte of its author, through the URL rules.
    WriteRelays,
    /// The coverage of the sessions that ended on the insert days, with the `since` of the configuration of the last one.
    Sessions(&'static str),
    /// `deletion`: the kind 5 by one statement, the kind 62 through the URL rules.
    Deletion,
}

/// One table of the day job.
#[derive(Debug)]
pub(super) struct Step {
    pub(super) table: &'static str,
    /// The tables that the step reads, so their steps of the day come first.
    pub(super) after: &'static [&'static str],
    pub(super) place: Place,
    fill: Fill,
}

impl Step {
    /// Whether the step reads the working tables.
    pub(super) fn reads_pass(&self) -> bool {
        self.place != Place::Whole && !matches!(self.fill, Fill::Sessions(_))
    }
}

/// Every step, each one below the steps of `after`.
pub(super) const STEPS: &[Step] = &[
    Step {
        table: "kind_day",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("kind_day"),
    },
    Step {
        table: "relay_day",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_day"),
    },
    Step {
        table: "relay_kind_month",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_kind_month"),
    },
    Step {
        table: "relay_span",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("relay_span"),
    },
    Step {
        table: "author_kind",
        after: &[],
        place: Place::Once,
        fill: Fill::File("author_kind"),
    },
    Step {
        table: "coverage_span",
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_span"),
    },
    Step {
        table: "coverage_month",
        after: &[],
        place: Place::Attach,
        fill: Fill::Sessions("coverage_month"),
    },
    Step {
        table: "author_day",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("author_day"),
    },
    Step {
        table: "active_authors",
        after: &["author_day"],
        place: Place::Attach,
        fill: Fill::Periods("active_authors"),
    },
    Step {
        table: "current",
        after: &[],
        place: Place::Once,
        fill: Fill::File("current"),
    },
    Step {
        table: "deletion",
        after: &[],
        place: Place::Attach,
        fill: Fill::Deletion,
    },
    Step {
        table: "follows",
        after: &["current"],
        place: Place::Whole,
        fill: Fill::Chunks {
            kind: 3,
            file: "follows",
        },
    },
    Step {
        table: "relay_list",
        after: &["current"],
        place: Place::Whole,
        fill: Fill::RelayList,
    },
    Step {
        table: "relay_list_stats",
        after: &["author_day", "current", "relay_list"],
        place: Place::Whole,
        fill: Fill::Classes("relay_list_stats"),
    },
    Step {
        table: "write_relay_span",
        after: &["current"],
        place: Place::Whole,
        fill: Fill::WriteRelays,
    },
    Step {
        table: "author_relay",
        after: &[],
        place: Place::Attach,
        fill: Fill::File("author_relay"),
    },
    Step {
        table: "relay_declared",
        after: &["relay_list", "author_relay"],
        place: Place::Whole,
        fill: Fill::File("relay_declared"),
    },
];

/// Runs `step` for the insert day `day` and writes its checkpoint with `done`, the last insert day that the table then
/// holds. The error of a step leaves `failed` in the checkpoint, but for a `sum` table whose rows never began to go in
/// place: it is whole, and the step runs again (docs/spec/statistics.md#sum-once).
pub(super) async fn run(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    day: u16,
    done: i32,
) -> Result<(), Error> {
    let Err(error) = in_place(job, session, step, day, done).await else {
        return Ok(());
    };
    if step.place != Place::Once {
        // With an engine or the session gone this write fails too, and the first error says what happened: the table
        // keeps its checkpoint, and the step runs again.
        let _ = session
            .change(job, step.table, |row| row.state = State::Failed)
            .await;
    }
    Err(error)
}

async fn in_place(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    day: u16,
    done: i32,
) -> Result<(), Error> {
    let next = place::next(job.store, step.table).await?;
    // A whole table reads its rows up to `done`, as far as the tables of `after` go.
    let last = u16::try_from(done).map_err(|_| Error::NoInsertDay { day: done })?;
    fill(job, session, step.fill, (day, last)).await?;
    // The rows go in place only while the locks are held: another run could fill the same `<table>_next`.
    match step.place {
        Place::Attach => {
            session.prove().await?;
            place::attach(job.store, next).await?;
        }
        Place::Once => {
            session
                .change(job, step.table, |row| row.state = State::Failed)
                .await?;
            place::attach(job.store, next).await?;
        }
        Place::Whole => {
            session.prove().await?;
            place::exchange(job.store, next).await?;
        }
    }
    session
        .change(job, step.table, |row| {
            row.state = State::Ok;
            row.done_ins = done;
        })
        .await
}

async fn fill(
    job: Job<'_>,
    session: &Session,
    fill: Fill,
    (d1, d2): (u16, u16),
) -> Result<(), Error> {
    let days = [("d1", d1.into()), ("d2", d2.into())];
    match fill {
        Fill::File(file) => send(job, session, file, &days).await,
        Fill::Periods(file) => {
            for period in ["day", "week", "month"] {
                let params = [&days[..], &[("period", period.into())]].concat();
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Classes(file) => {
            for class in ["relay", "size", "age", "known", "active"] {
                let params = [&days[..], &[("class", class.into())]].concat();
                send(job, session, file, &params).await?;
            }
            Ok(())
        }
        Fill::Chunks { kind, file } => {
            for c in current_bytes(job, kind).await? {
                send(job, session, file, &[("c", c.into())]).await?;
            }
            Ok(())
        }
        Fill::Sessions(file) => {
            let asked = job.store.asked_at(d2).await?;
            let since = asked.map_or(u64::MAX, |asked| asked.since);
            let params = [&days[..], &[("since", since.into())]].concat();
            send(job, session, file, &params).await
        }
        Fill::RelayList => relay_list(job, session).await,
        Fill::WriteRelays => write_relays(job, session, d2).await,
        Fill::Deletion => {
            send(job, session, "deletion", &days).await?;
            vanish(job, session).await
        }
    }
}

async fn send(
    job: Job<'_>,
    session: &Session,
    file: &'static str,
    params: Params<'_>,
) -> Result<(), Error> {
    run::statement(job, session, sql::load(file)?, params, file).await
}

/// The first bytes of the authors with a current version of `kind`: the chunks of a whole table, at most 256
/// (docs/spec/statistics.md#follows).
async fn current_bytes(job: Job<'_>, kind: u16) -> Result<Vec<u8>, Error> {
    const FILE: &str = "current_bytes";
    run::rows(job, sql::load(FILE)?, &[("kind", kind.into())], FILE).await
}

/// One URL of a relay list, as `relay_list.sql` reads it and `relay_list_rows.sql` writes it.
#[derive(Row, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Listed {
    author: String,
    url: String,
    marker: String,
}

/// The rows of `relay_list`: each listed URL in canonical form, without the URLs that the rules reject and without the
/// duplicates (docs/spec/statistics.md#relay-list).
async fn relay_list(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "relay_list";
    for c in current_bytes(job, 10_002).await? {
        let listed: Vec<Listed> =
            run::rows(job, sql::load(FILE)?, &[("c", c.into())], FILE).await?;
        let rows = canonical_rows(listed, |row| Some(&mut row.url));
        insert(job, session, "relay_list_rows", &rows).await?;
    }
    Ok(())
}

/// One row of `write_relay_span.sql`: a version, or one of its write relays.
#[derive(Row, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Written {
    author: String,
    /// `''`: the row of the version itself.
    url: String,
    t_from: u64,
    t_to: u64,
    list: String,
    known: u8,
}

/// The rows of `write_relay_span` from the versions up to the insert day `last`, the last one that `current` holds
/// (docs/spec/statistics.md#write-relay-span).
async fn write_relays(job: Job<'_>, session: &Session, last: u16) -> Result<(), Error> {
    const BYTES: &str = "write_relay_span_bytes";
    const FILE: &str = "write_relay_span";
    // The bytes come from the versions and not from `current`, which leaves out one that came again after its month was
    // removed: an author with no other version would have no row here.
    let bytes: Vec<u8> = run::rows(job, sql::load(BYTES)?, &[("d", last.into())], BYTES).await?;
    for c in bytes {
        let params = [("c", c.into()), ("d", last.into())];
        let written: Vec<Written> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
        let rows = canonical_rows(written, |row| (!row.url.is_empty()).then_some(&mut row.url));
        insert(job, session, "write_relay_span_rows", &rows).await?;
    }
    Ok(())
}

/// `rows` with the URL of each one, where `url` gives one, in canonical form, without the rows whose URL the rules reject
/// and without the duplicates that the forms of one URL make.
fn canonical_rows<T: Ord>(rows: Vec<T>, url: impl Fn(&mut T) -> Option<&mut String>) -> Vec<T> {
    let mut rows: Vec<T> = rows
        .into_iter()
        .filter_map(|mut row| {
            if let Some(url) = url(&mut row) {
                *url = canonical(url).ok()?.as_str().to_owned();
            }
            Some(row)
        })
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// One vanish request, as `deletion_vanish.sql` reads it and `deletion_vanish_rows.sql` writes it.
#[derive(Row, Serialize, Deserialize)]
struct Vanish {
    author: String,
    urls: Vec<String>,
    /// 1: the request names `ALL_RELAYS`.
    every: u8,
    created_at: u64,
}

/// The vanish rows of `deletion`: the relays of each request in canonical form, sorted, each once
/// (docs/spec/statistics.md#deletion).
async fn vanish(job: Job<'_>, session: &Session) -> Result<(), Error> {
    const FILE: &str = "deletion_vanish";
    let mut rows: Vec<Vanish> = run::rows(job, sql::load(FILE)?, &[], FILE).await?;
    for row in &mut rows {
        row.urls = row
            .urls
            .iter()
            .filter_map(|url| Some(canonical(url).ok()?.as_str().to_owned()))
            .collect();
        row.urls.sort_unstable();
        row.urls.dedup();
    }
    insert(job, session, "deletion_vanish_rows", &rows).await
}

/// Sends `rows` inline to `file`, an `INSERT … SELECT … FROM input(…)`. Such a statement takes no parameter: with one,
/// the client sends the text as a form field, which the engine cuts at 128 KiB (`http_max_field_value_size`).
async fn insert<T: Serialize>(
    job: Job<'_>,
    session: &Session,
    file: &'static str,
    rows: &[T],
) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut text = format!("{} FORMAT JSONEachRow\n", sql::load(file)?);
    for row in rows {
        text += &serde_json::to_string(row).map_err(Error::Json)?;
        text.push('\n');
    }
    run::statement(job, session, &text, &[], file).await
}

#[cfg(test)]
mod tests {
    use super::STEPS;

    // Property: a table is in the order once, and below every table that its step reads, so one walk of the list runs
    // each step after its predecessors. Source of truth: the order of docs/spec/statistics.md#day-job, written here.
    #[test]
    fn each_step_is_below_its_predecessors() {
        for (i, step) in STEPS.iter().enumerate() {
            let above: Vec<&str> = STEPS[..i].iter().map(|s| s.table).collect();
            assert!(!above.contains(&step.table), "{} twice", step.table);
            for table in step.after {
                assert!(above.contains(table), "{} before {table}", step.table);
            }
        }
        for (table, after) in [
            ("active_authors", "author_day"),
            ("follows", "current"),
            ("relay_list", "current"),
            ("relay_list_stats", "relay_list"),
            ("write_relay_span", "current"),
            ("relay_declared", "relay_list"),
            ("relay_declared", "author_relay"),
        ] {
            let step = STEPS.iter().find(|s| s.table == table);
            assert!(step.is_some_and(|s| s.after.contains(&after)), "{table}");
        }
    }
}
