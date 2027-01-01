//! `invariant_day`: the invariant checks of one closed insert day (docs/spec/data.md#write-chain). maintain runs the
//! checks; this keeps their last result.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    Invariant {
        CopiesWithoutEvent = "copies_without_event",
        EventsWithoutCopy = "events_without_copy",
    }
}

/// One check of one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// The insert day, days since 1970-01-01 UTC.
    pub insert_day: i32,
    pub name: Invariant,
    /// Rows that break it; 0: it holds.
    pub value: i64,
    pub checked_at: SystemTime,
    /// The time the check took.
    pub ms: i32,
}

/// Writes the result of `check`: a check of a day run again replaces the row.
pub async fn put(c: &impl GenericClient, check: &Check) -> Result<(), Error> {
    c.execute(
        "INSERT INTO invariant_day (insert_day, name, value, checked_at, ms) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (insert_day, name) DO UPDATE SET value = EXCLUDED.value, checked_at = EXCLUDED.checked_at, \
           ms = EXCLUDED.ms",
        &[
            &check.insert_day,
            &check.name.as_str(),
            &check.value,
            &check.checked_at,
            &check.ms,
        ],
    )
    .await
    .map_err(pg_error("put an invariant check"))?;
    Ok(())
}

/// Deletes the checks of the insert days from `day` on.
pub async fn forget_from(c: &impl GenericClient, day: i32) -> Result<(), Error> {
    c.execute("DELETE FROM invariant_day WHERE insert_day >= $1", &[&day])
        .await
        .map_err(pg_error("delete the checks of days that have not ended"))?;
    Ok(())
}

/// The newest insert day up to `to` with every check; `None` with none.
pub async fn last_whole(c: &impl GenericClient, to: i32) -> Result<Option<i32>, Error> {
    let at = "read the last checked insert day";
    let row = c
        .query_one(
            "SELECT max(insert_day) FROM \
               (SELECT insert_day FROM invariant_day WHERE insert_day <= $1 GROUP BY insert_day HAVING count(*) = 2) AS whole",
            &[&to],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// The rows of one check over its days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sum {
    pub name: Invariant,
    pub value: i64,
    /// The days whose value is above 0, in order.
    pub days: Vec<i32>,
}

/// The sum of each check over the days up to `to`; a check with no row is not in the answer.
pub async fn sums(c: &impl GenericClient, to: i32) -> Result<Vec<Sum>, Error> {
    let at = "read the stored invariant checks";
    c.query(
        "SELECT name, sum(value)::bigint, coalesce(array_agg(insert_day ORDER BY insert_day) FILTER (WHERE value > 0), '{}') \
         FROM invariant_day WHERE insert_day <= $1 GROUP BY name",
        &[&to],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Sum {
            name: get(r, 0, at)?,
            value: get(r, 1, at)?,
            days: get(r, 2, at)?,
        })
    })
    .collect()
}
