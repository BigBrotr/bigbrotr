//! The month of `selective_absence` and `selective_absence_author` (docs/spec/statistics.md#selective-absence): the
//! pairs of an event and a relay go into a working table slice by slice, and each table is counted from it once. Two
//! slices can cut a day, and what an author's client does with its relay list shows in the whole month alone.

use super::{ABSENCE, Table, in_slices};
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Job, Params, Session};
use crate::stats::sql;

const WORK: &str = "absence_pairs";

/// Fills the two `<table>_next` with `month`, from the rows up to the insert day `d`. The working table is new before the
/// first statement and after the last one.
pub(super) async fn fill(
    job: Job<'_>,
    session: &Session,
    table: Table,
    params: Params<'_>,
    (month, d): (u32, u16),
    k: u64,
) -> Result<(), Error> {
    session.prove().await?;
    place::renew(job.store, WORK).await?;
    let target = Target::Working(WORK);
    in_slices(job, session, table, target, params, (month, d), k).await?;
    let of = [("m", month.into()), ("d", d.into())];
    for (file, table) in ["absence_by_kind", "absence_by_author"]
        .into_iter()
        .zip(ABSENCE)
    {
        run::statement(job, session, sql::load(file)?, &of, table).await?;
    }
    session.prove().await?;
    place::renew(job.store, WORK).await
}
