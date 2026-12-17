//! `invariant_day`: the invariant checks of one closed insert day (docs/spec/data.md#write-chain). maintain runs the
//! checks; this keeps their last result.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Invariant {
        SightingsWithoutEvent = "sightings_without_event",
        EventsWithoutSighting = "events_without_sighting",
    }
}

/// One check of one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// The insert day, days since 1970-01-01 UTC.
    pub ins: i32,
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
        "INSERT INTO invariant_day (ins, name, value, checked_at, ms) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (ins, name) DO UPDATE SET value = EXCLUDED.value, checked_at = EXCLUDED.checked_at, \
           ms = EXCLUDED.ms",
        &[
            &check.ins,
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
