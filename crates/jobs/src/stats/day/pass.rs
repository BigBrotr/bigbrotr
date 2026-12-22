//! The day pass (docs/spec/statistics.md#day-job): the three working tables that every step of a day reads.

use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{Job, Rows, Session, Sliced, count, removed, sliced, slices};
use crate::stats::sql;

/// The working tables, each one after the tables that its file reads.
const TABLES: [&str; 3] = ["day_pairs", "day_events", "day_new"];

/// Makes the working tables new and fills them with the insert days `d1` to `d2`, one slice of at most `k` rows of
/// those days at a time. `session` holds the job lock `day_pass`.
pub async fn pass(
    job: Job<'_>,
    session: &Session,
    (d1, d2): (u16, u16),
    k: u64,
) -> Result<(), Error> {
    for table in TABLES {
        session.prove().await?;
        place::renew(job.store, table).await?;
    }
    let months = async |what: &[&str]| -> Result<Vec<u32>, Error> {
        Ok(removed(job, what).await?.iter().map(|r| r.0).collect())
    };
    let ev = months(&["months", "keep"]).await?;
    let sg = months(&["months", "keep", "provenance"]).await?;
    let params = [
        ("d1", d1.into()),
        ("d2", d2.into()),
        ("every", false.into()),
        ("removed_ev", ev.into()),
        ("removed_sg", sg.into()),
    ];
    let rows = Rows::Record {
        tables: &["sightings", "events"],
        days: (d1, d2),
    };
    for slice in slices(&count(job, rows, 0..=u64::MAX, k).await?, k) {
        for table in TABLES {
            let fill = Sliced {
                target: Target::Working(table),
                sql: sql::load(table)?,
                params: &params,
                rows,
            };
            sliced(job, session, fill, slice).await?;
        }
    }
    Ok(())
}
