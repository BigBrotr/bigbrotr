//! `headline_log` (docs/spec/statistics.md#headline-log): what this installation showed after each closed insert day. The
//! job of a day writes its rows once, when its last table is done and before a table starts the next day; no rebuild
//! corrects them.

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::stats::day::step::STEPS;
use crate::stats::monthly::{self, whole};
use crate::stats::run::{self, FROM_EVENTS, Job, Session, removed};
use crate::stats::sql;

pub(super) const TABLE: &str = "headline_log";
/// The one `INSERT` of a day.
const FILE: &str = "headline";

/// The headlines of each table, and whether they carry the coverage of their period (docs/spec/statistics.md).
const HEADLINES: &[(&str, bool, &[&str])] = &[
    (
        "seen_day",
        false,
        &[
            "events_total",
            "received_bytes_total",
            "events_on_relays_total",
        ],
    ),
    (
        "author_dist",
        false,
        &["authors_total", "authors_one_event", "one_time_keys"],
    ),
    ("kind_day", true, &["events_day", "events_month"]),
    (
        "active_authors",
        true,
        &["authors_day", "authors_week", "authors_month"],
    ),
    (
        "author_cohort",
        true,
        &["authors_new_month", "authors_two_days_month"],
    ),
    ("author_volume_month", true, &["authors_note_month"]),
    (
        "holder_month",
        true,
        &["relays_month", "relays_half", "relays_90"],
    ),
    ("replication", true, &["one_relay_share", "relays_p50"]),
    ("relay_census_day", false, &["relays_answered"]),
];

/// The tables of the day job that `month_coverage` reads.
const COVERAGE: [&str; 3] = ["coverage_month", "relay_kind_month", "replication"];

/// The newest insert day whose job began, the checkpoint of the job row `headline`: a run that stopped between the last
/// table of the day and the log leaves it open, and the next run ends it.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) struct Mark {
    pub(super) day: Day,
    /// The rows of the day are not written.
    pub(super) open: bool,
}

const MARK: &str = "headline";

impl Mark {
    pub(super) async fn read(session: &Session) -> Result<Mark, Error> {
        match session.position(MARK).await? {
            Some(mark) => serde_json::from_value(mark).map_err(Error::Json),
            None => Ok(Mark::default()),
        }
    }

    /// The job of `day` begins. A day at or before the mark had its turn: a table that failed on it gets it now, and its
    /// names have no row.
    pub(super) async fn begin(&mut self, session: &Session, day: Day) -> Result<(), Error> {
        if day > self.day {
            *self = Mark { day, open: true };
            self.put(session).await?;
        }
        Ok(())
    }

    /// Writes the rows of the open day. After an error the day stays open for the next run, unless a table of this one
    /// starts the day after it.
    pub(super) async fn end(&mut self, job: Job<'_>, session: &Session) -> Result<(), Error> {
        self.open = false;
        write(job, session, self.day).await?;
        self.put(session).await
    }

    async fn put(self, session: &Session) -> Result<(), Error> {
        let mark = serde_json::to_value(self).map_err(Error::Json)?;
        session.set_position(MARK, &mark).await
    }
}

/// One `INSERT` with the rows of `day`, for each name whose tables all stand at it.
async fn write(job: Job<'_>, session: &Session, day: Day) -> Result<(), Error> {
    let mut covered = true;
    for table in COVERAGE {
        covered &= stands(job, session, table, day).await?;
    }
    let mut names: Vec<&str> = Vec::new();
    for &(table, coverage, of) in HEADLINES {
        if (covered || !coverage) && stands(job, session, table, day).await? {
            names.extend(of);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    let params: [(&str, Value); 3] = [
        ("d", d.into()),
        ("names", names.into()),
        ("kept_from", kept_from(job).await?.into()),
    ];
    let sql = job.store.job_views(sql::load(FILE)?)?;
    run::statement(job, session, &sql, &params, FILE).await
}

/// Whether `table` holds the numbers of the cut `day`: a table of the day job has that day and no later one, and a
/// table of the month end has had each run that is due at it.
async fn stands(job: Job<'_>, session: &Session, table: &str, day: Day) -> Result<bool, Error> {
    if STEPS.iter().any(|step| step.table == table) {
        let row = derived::get(&session.pg, table).await?;
        return Ok(row.is_some_and(|row| row.state == State::Ok && row.done_ins == day));
    }
    if let Some(table) = whole::TABLES.into_iter().find(|t| t.name == table) {
        return whole::stands(session, table, day).await;
    }
    match monthly::tables()?.into_iter().find(|t| t.name == table) {
        Some(table) => monthly::stands(job, session, table, day).await,
        None => Err(Error::NoTable {
            name: table.to_owned(),
        }),
    }
}

/// The first day, as a day number, of the oldest month that the totals of authors cover; 0: all time.
async fn kept_from(job: Job<'_>) -> Result<u16, Error> {
    const FILE: &str = "headline_kept_from";
    let removed = removed(job, FROM_EVENTS).await?;
    // The months are in order, and that from 2040, the number 1, is none that a prune removes before another.
    let Some(&(oldest, _)) = removed.iter().find(|&&(month, _)| month != 1) else {
        return Ok(0);
    };
    let params = [("removed", (*monthly::seconds(oldest)?.end()).into())];
    let from: Vec<u16> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(from.first().copied().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{FILE, HEADLINES};
    use crate::stats::sql;

    // Property: the file has one `SELECT` for each name of the list and none for another, and each reads the view of the
    // table that decides whether the name is written. Source of truth: the table of docs/spec/statistics.md#headline-log.
    #[test]
    fn a_select_per_name() {
        let spec = include_str!("../../../../docs/spec/statistics.md");
        let section = spec.split("### headline_log").nth(1).unwrap();
        let rows = section
            .split("\n\n")
            .find(|p| p.starts_with("| Name"))
            .unwrap();
        let mut listed = Vec::new();
        for row in rows.lines().skip(2) {
            let cells: Vec<&str> = row.split(" | ").collect();
            let names = cells[0].split('`').skip(1).step_by(2);
            listed.extend(names.map(|name| (name, cells[3])));
        }
        let ours: Vec<(&str, &str)> = HEADLINES
            .iter()
            .flat_map(|(table, _, names)| names.iter().map(move |name| (*name, *table)))
            .collect();
        assert_eq!(listed.len(), ours.len());
        let text = sql::load(FILE).unwrap();
        for (name, table) in ours {
            let (_, from) = listed.iter().find(|(n, _)| *n == name).unwrap();
            assert!(from.contains(&format!("`{table}`")), "{name}: {from}");
            assert_eq!(
                text.matches(&format!("'{name}' AS name")).count(),
                1,
                "{name}"
            );
        }
        assert_eq!(text.matches(" AS name").count(), listed.len());
    }
}
