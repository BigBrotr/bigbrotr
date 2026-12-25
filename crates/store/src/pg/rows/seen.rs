//! `seen`: what collect has written since its first epoch (docs/spec/data.md#postgresql, docs/spec/api.md#res-status),
//! one row for each lane, so the epoch transactions of the two never wait for one row. The epoch transaction adds to
//! the row of its lane, so it counts each acknowledged epoch once and no other. `migrate` writes no row: a `restore`
//! finds the engines of a new installation empty.

use std::collections::HashSet;
use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::writer::Lane;
use crate::{Error, pg_error};

/// What one epoch adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    /// The bodies whose id the record did not hold before the epoch.
    pub events: u64,
    pub sightings: u64,
    /// The relays of its sightings. One that the row names already changes nothing, but the whole list is written
    /// again: the writer leaves it out (`relays`).
    pub relays: Vec<i32>,
    /// The insert day, a day number, and the seal time.
    pub ins: u16,
    pub at: SystemTime,
}

/// Adds an epoch of `lane`; the first one makes the row. The two day counts are of `ins` and of the day before it: an
/// epoch of the next day moves them, and one of an earlier day, after the clock of the host was set back, starts them
/// again.
pub async fn add(c: &impl GenericClient, lane: Lane, e: &Added) -> Result<(), Error> {
    let bigint = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    c.execute(
        "INSERT INTO seen AS s (lane, events, sightings, relays, since, ins, events_ins, events_before) \
         VALUES ($6, $1, $2, ARRAY(SELECT DISTINCT r FROM unnest($3::integer[]) r ORDER BY r), $4, $5, $1, 0) \
         ON CONFLICT (lane) DO UPDATE SET \
           events = s.events + EXCLUDED.events, sightings = s.sightings + EXCLUDED.sightings, \
           relays = CASE WHEN cardinality(EXCLUDED.relays) = 0 THEN s.relays ELSE \
             ARRAY(SELECT r FROM unnest(s.relays) r UNION SELECT r FROM unnest(EXCLUDED.relays) r ORDER BY 1) END, \
           ins = EXCLUDED.ins, \
           events_ins = EXCLUDED.events_ins + CASE WHEN EXCLUDED.ins = s.ins THEN s.events_ins ELSE 0 END, \
           events_before = CASE EXCLUDED.ins WHEN s.ins THEN s.events_before WHEN s.ins + 1 THEN s.events_ins ELSE 0 END",
        &[
            &bigint(e.events),
            &bigint(e.sightings),
            &e.relays,
            &e.at,
            &i32::from(e.ins),
            &lane.as_str(),
        ],
    )
    .await
    .map_err(pg_error("count an epoch in what collect has seen"))?;
    Ok(())
}

/// The relays that the row of `lane` names; none before its first epoch.
pub(crate) async fn relays(c: &impl GenericClient, lane: Lane) -> Result<HashSet<i32>, Error> {
    let at = "read the relays that collect has seen";
    let row = c
        .query_opt("SELECT relays FROM seen WHERE lane = $1", &[&lane.as_str()])
        .await
        .map_err(pg_error(at))?;
    let relays: Option<Vec<i32>> = row.map(|r| get(&r, 0, at)).transpose()?;
    Ok(relays.unwrap_or_default().into_iter().collect())
}

/// The rows of both lanes as one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub events: i64,
    pub sightings: i64,
    /// The relays that gave a sighting, in either lane.
    pub relays: i32,
    /// The seal of the first epoch.
    pub since: SystemTime,
    /// The insert day of the newest epoch.
    pub ins: i32,
    /// The new events of `ins`, and of the day before it.
    pub events_ins: i64,
    pub events_before: i64,
}

impl Seen {
    /// The new events of the insert day `day`: with no epoch since a midnight, the day of the row is not today.
    pub fn events_of(&self, day: i64) -> i64 {
        match day - i64::from(self.ins) {
            0 => self.events_ins,
            -1 => self.events_before,
            _ => 0,
        }
    }
}

/// `None` before the first acknowledged epoch. The newest insert day is that of the lane which is further: the counts
/// of the other lane move with it.
pub async fn read(c: &impl GenericClient) -> Result<Option<Seen>, Error> {
    let at = "read what collect has seen";
    c.query_opt(
        "WITH newest AS (SELECT max(ins) AS ins FROM seen) \
         SELECT sum(events)::bigint, sum(sightings)::bigint, \
           (SELECT count(DISTINCT r)::integer FROM seen, unnest(relays) AS r), min(since), newest.ins, \
           sum(CASE WHEN s.ins = newest.ins THEN events_ins ELSE 0 END)::bigint, \
           sum(CASE s.ins WHEN newest.ins THEN events_before WHEN newest.ins - 1 THEN events_ins ELSE 0 END)::bigint \
         FROM seen AS s, newest GROUP BY newest.ins",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| {
        Ok(Seen {
            events: get(&r, 0, at)?,
            sightings: get(&r, 1, at)?,
            relays: get(&r, 2, at)?,
            since: get(&r, 3, at)?,
            ins: get(&r, 4, at)?,
            events_ins: get(&r, 5, at)?,
            events_before: get(&r, 6, at)?,
        })
    })
    .transpose()
}
