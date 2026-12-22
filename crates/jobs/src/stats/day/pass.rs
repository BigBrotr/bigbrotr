//! The day pass (docs/spec/statistics.md#day-job): the three working tables that every step of a day reads.

use crate::Error;
use crate::stats::run::{self, Job, Session, Slice, count, place, slices};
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
    let ev = removed(job, &["months", "keep"]).await?;
    let sg = removed(job, &["months", "keep", "provenance"]).await?;
    let counts = count(job, &["sightings", "events"], (d1, d2), 0..=u64::MAX, k).await?;
    for Slice { a, b } in slices(&counts, k) {
        let params = [
            ("a", a.into()),
            ("b", b.into()),
            ("d1", d1.into()),
            ("d2", d2.into()),
            ("every", false.into()),
            ("removed_ev", ev.clone().into()),
            ("removed_sg", sg.clone().into()),
        ];
        for table in TABLES {
            run::statement(job, session, sql::load(table)?, &params, table).await?;
        }
    }
    Ok(())
}

/// The months (partition values) that the prune actions `what` removed whole. A `running` action marks its months
/// already (docs/spec/data.md#small-record).
async fn removed(job: Job<'_>, what: &[&str]) -> Result<Vec<u32>, Error> {
    const FILE: &str = "removed_months";
    run::rows(job, sql::load(FILE)?, &[("what", what.into())], FILE).await
}
