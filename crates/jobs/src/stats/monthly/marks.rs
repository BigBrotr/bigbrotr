//! The months of a monthly table that another relay map moves (docs/spec/statistics.md#moved), in the position of the job
//! `moved:<table>`: the table counts by the loaded map once each of them ran again.

use std::collections::BTreeMap;

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived;
use serde::{Deserialize, Serialize};

use super::{AGAIN_DAYS, AGAIN_PERCENT, Table, last_runs};
use crate::Error;
use crate::stats::rebuild::{kept_canon, months_of};
use crate::stats::run::{Job, Session};

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Marks {
    /// The relay map that the table waits for.
    version: i32,
    /// The months that wait, each with the sightings of the addresses that the map moved.
    months: BTreeMap<u32, u64>,
}

impl Marks {
    /// The marks of `table`, whose rows count by the map `canon`; those of a map that it has already are over.
    pub(super) async fn of(session: &Session, table: &str, canon: i32) -> Result<Marks, Error> {
        let marks = session.position(&name_of(table)).await?;
        let marks: Option<Marks> = marks
            .map(serde_json::from_value)
            .transpose()
            .map_err(Error::Json)?;
        Ok(marks
            .filter(|marks| marks.version > canon)
            .unwrap_or_default())
    }

    /// Whether `month`, which has `pairs` now and ran `days` ago, runs again for the map: at once when the map moved as
    /// many of them as another cause has to add, else as late as any month.
    pub(super) fn is_due(&self, month: u32, days: Day, pairs: u64) -> bool {
        self.months.get(&month).is_some_and(|&moved| {
            days >= AGAIN_DAYS
                || (moved > 0 && u128::from(moved) * 100 >= u128::from(pairs) * AGAIN_PERCENT)
        })
    }
}

fn name_of(table: &str) -> String {
    format!("moved:{table}")
}

/// The map that the rows of `table`, by the map `canon`, wait for, else `canon`.
pub(in crate::stats) async fn counts_by(
    session: &Session,
    table: &str,
    canon: i32,
) -> Result<i32, Error> {
    let marks = Marks::of(session, table, canon).await?;
    Ok(marks.version.max(canon))
}

/// Makes `table` wait for the map `version`, which moved `months`. A month that never ran, or that is kept, waits for
/// nothing. The caller holds the lock of the runs.
pub(in crate::stats) async fn set(
    job: Job<'_>,
    session: &Session,
    table: Table,
    version: i32,
    months: &BTreeMap<u32, u64>,
) -> Result<(), Error> {
    let Some(row) = derived::get(&session.pg, table.name).await? else {
        return Ok(());
    };
    let runs = last_runs(session, table.name).await?;
    let is_kept = |month: &u32| i32::try_from(*month).is_ok_and(|m| row.kept_months.contains(&m));
    let mut marks = Marks::of(session, table.name, row.canon).await?;
    marks.version = version;
    for (month, moved) in months {
        if runs.contains_key(month) && !is_kept(month) {
            let of = marks.months.entry(*month).or_default();
            *of = (*of).max(*moved);
        }
    }
    put(job, session, (table.name, table), marks).await
}

/// Takes `month` out of the marks of each table of the step of `table`: it ran by the map `version`, or is kept.
pub(super) async fn end(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    version: i32,
) -> Result<(), Error> {
    for name in table.step() {
        let Some(row) = derived::get(&session.pg, name).await? else {
            continue;
        };
        let mut marks = Marks::of(session, name, row.canon).await?;
        if version >= marks.version && marks.months.remove(&month).is_some() {
            put(job, session, (name, table), marks).await?;
        }
    }
    Ok(())
}

/// Writes `marks` of `name`, a table of the step of `table`; with no month in them the table counts by their map.
async fn put(
    job: Job<'_>,
    session: &Session,
    (name, table): (&str, Table),
    marks: Marks,
) -> Result<(), Error> {
    if marks.months.is_empty() {
        let gone = months_of(job, table.removals()).await?;
        let kept = kept_canon(job, name, &gone).await?;
        return session
            .change(job, name, |row| {
                row.canon = marks.version;
                row.canon_removed = kept;
            })
            .await;
    }
    let marks = serde_json::to_value(&marks).map_err(Error::Json)?;
    session.set_position(&name_of(name), &marks).await
}
