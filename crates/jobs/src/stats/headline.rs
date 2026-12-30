//! `headline_log` (docs/spec/statistics.md#headline-log): what this installation showed after each closed insert day. The
//! job of a day writes each headline once, when the tables that it reads are done and before one of them starts the next
//! day; no rebuild corrects them.

use std::collections::BTreeSet;

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};
use bigbrotr_store::pg::rows::job::{HEADLINE, Headlines};
use serde_json::Value;

use crate::Error;
use crate::stats::day::step::STEPS;
use crate::stats::failed::{self, Piece};
use crate::stats::monthly::{self, whole};
use crate::stats::run::{self, FROM_EVENTS, Job, Session, removed};
use crate::stats::sql;

pub(super) const TABLE: &str = "headline_log";
/// The `INSERT` of the headlines that are ready.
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

/// The tables that decide when a headline is written.
#[cfg(test)]
pub(super) fn sources() -> impl Iterator<Item = &'static str> {
    let of_names = HEADLINES.iter().map(|(table, ..)| *table);
    of_names.chain(COVERAGE)
}

/// The headlines of the newest insert day whose job began. A run that stopped leaves the others to the next one.
#[derive(Debug)]
pub(super) struct Mark(Headlines);

/// Names of one entry of `HEADLINES`, and what the entry says of them.
struct Left {
    table: &'static str,
    coverage: bool,
    names: Vec<&'static str>,
}

impl Mark {
    pub(super) async fn read(session: &Session) -> Result<Mark, Error> {
        let mark = session.position(HEADLINE).await?;
        let mark = mark.map(serde_json::from_value).transpose();
        Ok(Mark(mark.map_err(Error::Json)?.unwrap_or_default()))
    }

    pub(super) fn day(&self) -> Day {
        self.0.day
    }

    /// The job of `day` begins. The names of the day before it that are not written have no row then: their tables go on.
    pub(super) async fn begin(&mut self, session: &Session, day: Day) -> Result<(), Error> {
        if day > self.0.day {
            let written = BTreeSet::new();
            self.0 = Headlines { day, written };
            self.put(session).await?;
        }
        Ok(())
    }

    /// The headlines of the day that had no turn yet.
    fn left(&self) -> impl Iterator<Item = Left> {
        let is_left = |name: &&str| self.0.day > 0 && !self.0.written.contains(*name);
        HEADLINES
            .iter()
            .map(move |&(table, coverage, names)| Left {
                table,
                coverage,
                names: names.iter().copied().filter(is_left).collect(),
            })
            .filter(|left| !left.names.is_empty())
    }

    /// Those of `left` whose tables all stand at the day.
    async fn ready(&self, job: Job<'_>, session: &Session) -> Result<Vec<&'static str>, Error> {
        let mut covered = None;
        let mut ready = Vec::new();
        for left in self.left() {
            if left.coverage {
                let is_covered = match covered {
                    Some(covered) => covered,
                    None => self.is_covered(job, session).await?,
                };
                covered = Some(is_covered);
                if !is_covered {
                    continue;
                }
            }
            if stands(job, session, left.table, self.0.day).await? {
                ready.extend(left.names);
            }
        }
        Ok(ready)
    }

    async fn is_covered(&self, job: Job<'_>, session: &Session) -> Result<bool, Error> {
        for table in COVERAGE {
            if !stands(job, session, table, self.0.day).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `write` has a headline to write.
    pub(super) async fn is_due(&self, job: Job<'_>, session: &Session) -> Result<bool, Error> {
        Ok(!self.ready(job, session).await?.is_empty())
    }

    /// Whether a headline of the day waits for one of `tables`.
    pub(super) fn waits_for(&self, tables: &[&str]) -> bool {
        let reads_coverage = COVERAGE.iter().any(|table| tables.contains(table));
        self.left()
            .any(|left| tables.contains(&left.table) || left.coverage && reads_coverage)
    }

    /// Writes the headlines of the day whose tables are done, each once: after an error they stay for the next call, as
    /// long as no table that they read starts the day after it.
    pub(super) async fn write(&mut self, job: Job<'_>, session: &Session) -> Result<(), Error> {
        let names = self.ready(job, session).await?;
        if names.is_empty() {
            return Ok(());
        }
        if let Err(error) = write(job, session, self.0.day, &names).await {
            failed::note(session, TABLE, Piece::Day, &error).await;
            return Err(error);
        }
        failed::settle_all(session, TABLE).await?;
        (self.0.written).extend(names.into_iter().map(str::to_owned));
        self.put(session).await
    }

    async fn put(&self, session: &Session) -> Result<(), Error> {
        let mark = serde_json::to_value(&self.0).map_err(Error::Json)?;
        session.set_position(HEADLINE, &mark).await
    }
}

/// One `INSERT` with the rows `names` of `day`.
async fn write(job: Job<'_>, session: &Session, day: Day, names: &[&str]) -> Result<(), Error> {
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

    use bigbrotr_core::doc::Headline;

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
        // a reader of the log knows by the same list which numbers have a coverage
        for (_, coverage, names) in HEADLINES {
            for name in *names {
                let of = Headline::ALL.iter().find(|of| of.as_str() == *name);
                assert_eq!(of.unwrap().has_coverage(), *coverage, "{name}");
            }
        }
    }
}
