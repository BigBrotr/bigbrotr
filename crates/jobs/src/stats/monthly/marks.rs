//! The months of a monthly table that another relay map moves (docs/spec/statistics.md#moved): the table counts by that
//! map but for these, `moved_months` of its `derived` row, until each ran again.

use std::collections::BTreeMap;

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived;
use bigbrotr_store::pg::rows::derived::Derived;

use super::{AGAIN_DAYS, AGAIN_PERCENT, Table, last_runs};
use crate::Error;
use crate::stats::rebuild::{kept_canon, months_of};
use crate::stats::run::{Job, Session};

/// The months that wait, each with the sightings of the addresses that the map moved: the position of the job
/// `moved:<table>`.
pub(super) struct Marks(BTreeMap<u32, u64>);

impl Marks {
    /// The marks of the table of `row`, which says the months that still wait.
    pub(super) async fn of(session: &Session, row: &Derived) -> Result<Marks, Error> {
        let moved = session.position(&name_of(&row.tbl)).await?;
        let moved: Option<BTreeMap<u32, u64>> = moved
            .map(serde_json::from_value)
            .transpose()
            .map_err(Error::Json)?;
        let moved = moved.unwrap_or_default();
        let months = row
            .moved_months
            .iter()
            .filter_map(|&m| u32::try_from(m).ok());
        let of = |month| (month, moved.get(&month).copied().unwrap_or(0));
        Ok(Marks(months.map(of).collect()))
    }

    /// Whether `month`, which has `pairs` now and ran `days` ago, runs again for the map: at once when the map moved as
    /// many of them as another cause has to add, else as late as any month.
    pub(super) fn is_due(&self, month: u32, days: Day, pairs: u64) -> bool {
        self.0.get(&month).is_some_and(|&moved| {
            days >= AGAIN_DAYS
                || (moved > 0 && u128::from(moved) * 100 >= u128::from(pairs) * AGAIN_PERCENT)
        })
    }
}

fn name_of(table: &str) -> String {
    format!("moved:{table}")
}

/// Makes `table` count by the map `version`, but for `months`, which the map moved. A month that never ran, or that is
/// kept, waits for nothing. The caller holds the lock of the runs.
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
    let Marks(mut marks) = Marks::of(session, &row).await?;
    for (month, moved) in months {
        if runs.contains_key(month) && !is_kept(month) {
            let of = marks.entry(*month).or_default();
            *of = (*of).max(*moved);
        }
    }
    let gone = months_of(job, table.removals()).await?;
    let kept = kept_canon(job, table.name, &gone).await?;
    // The row says which months wait, so with a stop between the two writes the next run marks them again.
    let moved = serde_json::to_value(&marks).map_err(Error::Json)?;
    session.set_position(&name_of(table.name), &moved).await?;
    session
        .change(job, table.name, |row| {
            row.canon = version;
            row.canon_removed = kept;
            row.moved_months = marks
                .keys()
                .filter_map(|&m| i32::try_from(m).ok())
                .collect();
        })
        .await
}

/// Takes `month` out of the marks of each table of the step of `table`: it ran by the map `version`, or is kept. One that
/// ran by an older map than the others, from a table that has the newer one later, waits again.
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
        let month = i32::try_from(month).unwrap_or_default();
        let waits = version < row.canon;
        if waits != row.moved_months.contains(&month) {
            session
                .change(job, name, |row| {
                    row.moved_months.retain(|m| *m != month);
                    row.moved_months.extend(waits.then_some(month));
                })
                .await?;
        }
    }
    Ok(())
}
