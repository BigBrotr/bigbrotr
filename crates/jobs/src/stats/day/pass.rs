//! The day pass (docs/spec/statistics.md#day-job): the working tables that every step of a day reads. A rebuild
//! runs the same files for one month of `created_at` at a time (docs/spec/statistics.md#rebuild).

use std::ops::RangeInclusive;

use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    FROM_EVENTS, FROM_SIGHTINGS, Job, Session, Slice, Sliced, count, removed, sliced, slices,
};
use crate::stats::sql;

/// The working tables, each one after the tables that its file reads.
pub(in crate::stats) const TABLES: [&str; 4] = [PAIRS, EVENTS, NEW, TAGS];
pub(in crate::stats) const PAIRS: &str = "day_pairs";
pub(in crate::stats) const EVENTS: &str = "day_events";
pub(in crate::stats) const NEW: &str = "day_new";
pub(in crate::stats) const TAGS: &str = "day_tags";
/// The column `facets` of `day_new`, which is empty unless a step wants it: it takes a read of `content`.
pub(in crate::stats) const FACETS: &str = "facets";
/// The record tables that they are made from, whose rows the slices count.
pub(in crate::stats) const RECORD: &[&str] = &["sightings", "events"];

/// Makes the working tables new and fills them with the insert days `d1` to `d2`, one slice of at most `k` rows of
/// those days at a time, and returns the slices. `session` holds the job lock `day_pass`.
pub async fn pass(
    job: Job<'_>,
    session: &Session,
    days: (u16, u16),
    k: u64,
) -> Result<Vec<Slice>, Error> {
    let wanted = [&TABLES[..], &[FACETS]].concat();
    fill(job, session, &wanted, days, 0..=u64::MAX, k).await
}

/// Makes the working tables new and fills those of `wanted` with the events whose `created_at` is in `range`. From the
/// insert day 0 on every row is wanted, so no statement looks for the keys that the days touched. With no `day_events`
/// the arrival of an event in `day_new` is the end of its insert day. With `FACETS` wanted, `day_new` takes two sends
/// per slice: the kinds whose content gives a facet, then every other kind, whose content it does not read. Returns the
/// slices, which hold every row.
pub(in crate::stats) async fn fill(
    job: Job<'_>,
    session: &Session,
    wanted: &[&str],
    days: (u16, u16),
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Vec<Slice>, Error> {
    for table in TABLES {
        session.prove().await?;
        place::renew(job.store, table).await?;
    }
    let months = async |what| -> Result<Vec<u32>, Error> {
        Ok(removed(job, what).await?.iter().map(|r| r.0).collect())
    };
    let params = [
        ("d1", days.0.into()),
        ("d2", days.1.into()),
        ("every", (days.0 == 0).into()),
        ("removed_ev", months(FROM_EVENTS).await?.into()),
        ("removed_sg", months(FROM_SIGHTINGS).await?.into()),
    ];
    let tables: &[&str] = if wanted.contains(&PAIRS) {
        RECORD
    } else {
        &["events"]
    };
    let facets = wanted.contains(&FACETS);
    let sends = |content: bool| {
        let of_facets = [("facets", facets.into()), ("content", content.into())];
        [&params[..], &of_facets[..]].concat()
    };
    let (of_content, of_others) = (sends(true), sends(false));
    let slices = slices(&count(job, tables, days, range, k).await?, k);
    for &slice in &slices {
        for table in TABLES.into_iter().filter(|table| wanted.contains(table)) {
            let both = [&of_content[..], &of_others[..]];
            let sends = if table == NEW && facets {
                &both[..]
            } else {
                &both[1..]
            };
            for &params in sends {
                let fill = Sliced {
                    target: Target::Working(table),
                    sql: sql::load(table)?,
                    params,
                    tables,
                    days,
                };
                sliced(job, session, fill, slice).await?;
            }
        }
    }
    Ok(slices)
}
