//! The one count of sightings (docs/spec/statistics.md#sighting-count): `status`, `/v1/status`, `doctor` and the pages
//! print this number with its day, so no two of them differ.

use std::time::Duration;

use bigbrotr_core::doc::{Headline, MissingWord, SightingCount};
use bigbrotr_core::num::whole;

use crate::Query;
use crate::error::date;

/// How long a screen waits for the number (start value): it is one line of many, and a slow engine holds none of the
/// others. The read takes some milliseconds.
const WITHIN: Duration = Duration::from_secs(1);

/// The number of the last closed insert day, as `stats summary` gives it, from the client `ch` of a user that reads the
/// statistics. It sends no setting, for `reader_public` refuses each.
pub async fn sightings(ch: &clickhouse::Client) -> SightingCount {
    let (pairs, events) = (Headline::EventsOnRelaysTotal, Headline::EventsTotal);
    let sql = format!(
        "SELECT toUInt16(max(insert_day)), argMaxIf(value, insert_day, name = '{0}'), \
           argMaxIf(value, insert_day, name = '{1}') \
         FROM headline_log FINAL WHERE name IN ('{0}', '{1}')",
        pairs.as_str(),
        events.as_str()
    );
    let read = ch.query(&sql).fetch_one::<(u16, f64, f64)>();
    match tokio::time::timeout(WITHIN, read).await {
        Err(_) | Ok(Err(_)) => SightingCount::none(MissingWord::NotRead),
        // The table is empty until the job of the first closed day has ended.
        Ok(Ok((0, ..))) => SightingCount::none(MissingWord::NotYet),
        // Events on no relay: their provenance was never recorded.
        Ok(Ok((_, pairs, events))) if pairs <= 0.0 && events > 0.0 => {
            SightingCount::none(MissingWord::NotRecorded)
        }
        Ok(Ok((day, pairs, _))) => SightingCount {
            count: Some(whole(pairs)),
            as_of: Some(date(day.into())),
            missing: Default::default(),
        },
    }
}

impl Query {
    /// `sightings` of this record.
    pub async fn sightings(&self) -> SightingCount {
        sightings(self.store.clickhouse()).await
    }
}
