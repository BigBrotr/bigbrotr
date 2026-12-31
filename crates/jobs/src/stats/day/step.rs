//! The steps of the day job, one table each. A new table is an entry of `STEPS` and its SQL files.

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_store::pg::rows::derived::{self, State};
use serde::Serialize;

use super::lists;
use super::pass::{BODIES, EVENTS, FACETS, NEW, TABLES_COUNTED};
use super::urls;
use crate::Error;
use crate::stats::failed::{self, Piece};
use crate::stats::run::place::{Next, Target};
use crate::stats::run::{self, Cell, Job, Session, Slice, Sliced, each_sliced, place, sliced};
use crate::stats::sql;

/// How the rows of `<table>_next` go in place (docs/spec/statistics.md#in-place).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::stats) enum Place {
    /// The rows of the day are added. The same rows added again change no answer of the table.
    Attach,
    /// The rows of the day are added to a `sum` table, once (docs/spec/statistics.md#sum-once).
    Once,
}

/// What writes the rows of a step into `<table>_next`.
#[derive(Clone, Copy, Debug)]
enum Fill {
    /// The file of the table, one statement per slice of the working tables: a whole day does not fit one statement
    /// (docs/spec/statistics.md#parts).
    Slices,
    /// The same, for a table that would keep one of the rows that two slices write for one key: they go into
    /// `<table>_part`, whose form this is, and the file `<table>_sum` adds them up.
    Summed(&'static str),
    /// `list_span`: the lists of the kinds of the step, for the authors with a new version (`lists`).
    Lists,
    /// `write_relay_span`: the same through the URL rules.
    WriteRelays,
    /// `deletion`: the kind 5 by one statement, cut in two where it does not fit, the kind 62 through the URL rules.
    Deletion,
}

/// The kinds of the events whose tags a step reads. A richer row of one brings what its level left out, and the table is
/// counted again (docs/spec/statistics.md#richer-rows).
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) enum Tags {
    None,
    /// It reads these events and no other one.
    Only(&'static [u16]),
    /// It reads the other events too.
    Of(&'static [u16]),
}

impl Tags {
    pub(in crate::stats) fn reads(self, kind: u16) -> bool {
        match self {
            Tags::None => false,
            Tags::Only(kinds) | Tags::Of(kinds) => kinds.contains(&kind),
        }
    }
}

/// One table of the day job.
#[derive(Debug)]
pub(in crate::stats) struct Step {
    pub(in crate::stats) table: &'static str,
    /// The working tables that hold what the step reads, with those that they are made from, and `FACETS` for that column
    /// of `day_new`.
    pub(in crate::stats) pass: &'static [&'static str],
    pub(in crate::stats) tags: Tags,
    pub(in crate::stats) place: Place,
    fill: Fill,
}

impl Step {
    /// The kinds of the lists that the table holds; `None`: it is no table of lists. A day reads the working tables only to
    /// find the authors of new lists, so a rebuild of it reads the record and not the months.
    pub(in crate::stats) fn lists(&self) -> Option<&'static [u16]> {
        matches!(self.fill, Fill::Lists | Fill::WriteRelays).then(|| self.kinds())
    }

    /// The kinds of the events that the step reads in the working tables, so a rebuild of such tables alone reads no other
    /// body; none: every kind.
    pub(in crate::stats) fn kinds(&self) -> &'static [u16] {
        match self.tags {
            Tags::Only(kinds) => kinds,
            _ => &[],
        }
    }

    /// The form of `<table>_part` (`Fill::Summed`).
    pub(in crate::stats) fn part(&self) -> Option<&'static str> {
        match self.fill {
            Fill::Summed(form) => Some(form),
            _ => None,
        }
    }

    /// The table that the statements of a fill in slices write.
    fn target(&self) -> Target {
        if self.part().is_some() {
            Target::Part(self.table)
        } else {
            Target::Next(self.table)
        }
    }
}

/// The rows that one fill of a step writes, and where.
#[derive(Clone, Copy, Debug)]
pub(in crate::stats) struct Rows<'a> {
    /// The insert days. From the day 0 on: every row up to the last day, whatever the days of the working tables.
    pub(in crate::stats) days: (u16, u16),
    /// The `created_at` of the events. The working tables hold no other one.
    pub(in crate::stats) seconds: (u64, u64),
    /// The most rows of a slice.
    pub(in crate::stats) k: u64,
    /// The counted rows of the working tables.
    pub(in crate::stats) cells: &'a [Cell],
}

/// Every step. None reads the table of another one.
pub(in crate::stats) const STEPS: &[Step] = &[
    Step {
        table: "author_kind",
        pass: &[NEW],
        tags: Tags::None,
        place: Place::Once,
        fill: Fill::Slices,
    },
    Step {
        table: "current",
        pass: &[EVENTS, NEW],
        tags: Tags::None,
        place: Place::Once,
        fill: Fill::Slices,
    },
    Step {
        table: "deletion",
        pass: &[NEW],
        tags: Tags::Only(&[5, 62]),
        place: Place::Attach,
        fill: Fill::Deletion,
    },
    Step {
        table: "list_span",
        pass: &[EVENTS, NEW],
        tags: Tags::Only(&[3, 10_000]),
        place: Place::Attach,
        fill: Fill::Lists,
    },
    Step {
        table: WRITE_RELAYS,
        pass: &[EVENTS, NEW],
        tags: Tags::Only(lists::RELAYS),
        place: Place::Attach,
        fill: Fill::WriteRelays,
    },
    Step {
        table: "author_counts",
        pass: &[NEW, FACETS],
        tags: Tags::Of(&[1, 7, 1984]),
        place: Place::Attach,
        fill: Fill::Summed("AS author_counts ENGINE = MergeTree ORDER BY (pubkey, ins)"),
    },
];

/// The one table that keeps the rows of a month that a removal took from the record: a list holds in the months after it
/// too (docs/spec/data.md#prune-stats).
pub(in crate::stats) const WRITE_RELAYS: &str = "write_relay_span";

/// Runs `step` for the insert days `days`, whose working tables have the rows of `cells`, and writes its checkpoint with the last
/// one. The error of a step leaves `failed` in the checkpoint, but for a `sum` table whose rows never began to go in
/// place: it is whole, and the step runs again (docs/spec/statistics.md#sum-once). A step that ended at the history
/// guard, in a rebuild, is no failure.
pub(super) async fn run(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    days: (u16, u16),
    cells: &[Cell],
    k: u64,
) -> Result<(), Error> {
    let Err(error) = in_place(job, session, step, days, cells, k).await else {
        return Ok(());
    };
    // A `sum` table that stopped with its rows going in place is failed already, and only a rebuild makes it again.
    let row = derived::get(&session.pg, step.table).await;
    let is_cut = step.place == Place::Once
        && row.is_ok_and(|row| row.is_some_and(|row| row.state == State::Failed));
    let piece = if is_cut { Piece::Rebuild } else { Piece::Day };
    failed::note(session, step.table, piece, &error).await;
    if step.place != Place::Once && !matches!(error, Error::HistoryGuard) {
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
    days: (u16, u16),
    cells: &[Cell],
    k: u64,
) -> Result<(), Error> {
    let rows = Rows {
        days,
        seconds: (0, u64::MAX),
        k,
        cells,
    };
    let next = made(job, session, step, rows).await?;
    let next = run::settled(job, session, next).await?;
    // The rows go in place only while the locks are held: another run could fill the same `<table>_next`.
    match step.place {
        Place::Attach => session.prove().await?,
        Place::Once => {
            session
                .change(job, step.table, |row| row.state = State::Failed)
                .await?;
        }
    }
    place::attach(job.store, next, days.1.into()).await?;
    failed::settle(session, step.table).await?;
    session
        .change(job, step.table, |row| {
            row.state = State::Ok;
            row.done_ins = days.1.into();
        })
        .await
}

/// Makes `<table>_next` of `step` new, with `rows`.
async fn made(job: Job<'_>, session: &Session, step: &Step, rows: Rows<'_>) -> Result<Next, Error> {
    let next = new(job, step).await?;
    fill(job, session, step, rows).await?;
    sum(job, session, step).await?;
    Ok(next)
}

/// Makes `<table>_next` of `step` new, and its `<table>_part`.
pub(in crate::stats) async fn new(job: Job<'_>, step: &Step) -> Result<Next, Error> {
    let next = place::next(job.store, step.table).await?;
    if let Some(form) = step.part() {
        place::part(job.store, step.table, form).await?;
    }
    Ok(next)
}

/// Writes `<table>_next` of `step` from its `<table>_part`, when it has one.
pub(in crate::stats) async fn sum(
    job: Job<'_>,
    session: &Session,
    step: &Step,
) -> Result<(), Error> {
    if step.part().is_none() {
        return Ok(());
    }
    let file = format!("{}_sum", step.table);
    run::statement(job, session, sql::load(&file)?, &[], &file).await?;
    place::drop_part(job.store, step.table).await
}

/// Writes `rows` of the table of `step`.
pub(in crate::stats) async fn fill(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    rows: Rows<'_>,
) -> Result<(), Error> {
    match step.fill {
        Fill::Slices | Fill::Summed(_) => {
            let kinds = RESTRICTED.map(|kind| kind.0).to_vec();
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(step.table)?,
                params: &[("restricted", kinds.into())],
                tables: TABLES_COUNTED,
                days: rows.days,
            };
            each_sliced(job, session, fill, rows.cells, (rows.k, rows.k)).await
        }
        Fill::Lists => lists::spans(job, session, step.kinds(), rows.days, rows.k).await,
        Fill::WriteRelays => lists::relays(job, session, rows.days, rows.k).await,
        Fill::Deletion => {
            // Two parts can have rows of one key: the table keeps the largest of each.
            let fill = Sliced {
                target: step.target(),
                sql: sql::load(step.table)?,
                params: &[],
                tables: &[(BODIES, 1)],
                days: rows.days,
            };
            let slice = Slice::new(rows.seconds.0, rows.seconds.1);
            sliced(job, session, fill, slice).await?;
            vanish(job, session, fill, slice).await
        }
    }
}

/// The vanish rows of `deletion`, which `fill` writes for the events of `slice` too: the relays of each request in
/// canonical form (docs/spec/statistics.md#deletion).
async fn vanish(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    urls::renew(job, session).await?;
    let found = Sliced {
        target: urls::URLS,
        sql: sql::load("deletion_vanish_urls")?,
        ..fill
    };
    sliced(job, session, found, slice).await?;
    urls::forms(job, session).await?;
    let fill = Sliced {
        sql: sql::load("deletion_vanish")?,
        ..fill
    };
    sliced(job, session, fill, slice).await?;
    urls::drop_urls(job).await
}

/// Sends `rows` inline to `file`, an `INSERT … SELECT … FROM input(…)`. Such a statement takes no parameter: with one,
/// the client sends the text as a form field, which the engine cuts at 128 KiB (`http_max_field_value_size`).
pub(in crate::stats) async fn insert<T: Serialize>(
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
    #![allow(clippy::unwrap_used)]

    use super::super::pass::{EVENTS, FACETS, TABLES};
    use super::{Fill, STEPS};
    use crate::stats::sql;

    // Property: a step names in `pass` each working table that a file of it reads, so a rebuild never runs a file on a
    // working table that it left empty, and it fills no table for nothing; `current` and the lists also name `day_events`,
    // which gives a new event its arrival. Source of truth: the files of `sql/`.
    #[test]
    fn a_step_names_the_working_tables_of_its_files() {
        for step in STEPS {
            let names: &[&str] = match step.fill {
                Fill::Deletion => &["deletion", "deletion_vanish"],
                Fill::Lists | Fill::WriteRelays => &["list_weights", "list_versions"],
                Fill::Slices | Fill::Summed(_) => &[step.table],
            };
            let files: Vec<&str> = names.iter().map(|n| sql::load(n).unwrap()).collect();
            let code: Vec<&str> = files
                .iter()
                .flat_map(|file| file.lines())
                .filter(|line| !line.starts_with("--"))
                .collect();
            let names_it = |word: &str| code.iter().any(|line| line.contains(word));
            let mut read: Vec<&str> = TABLES
                .into_iter()
                .filter(|table| names_it(&format!("FROM {table}")))
                .collect();
            if names_it("arrival") {
                read.insert(0, EVENTS);
            }
            if names_it("facets") {
                read.push(FACETS);
            }
            assert_eq!(step.pass, read, "{}", step.table);
        }
    }
}
