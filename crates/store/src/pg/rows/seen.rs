//! `seen`: what collect has written since its first epoch (docs/spec/data.md#postgresql, docs/spec/api.md#res-status),
//! one row for each lane, so the epoch transactions of the two never wait for one row. The epoch transaction adds to
//! the row of its lane, so it counts each acknowledged epoch once and no other. `migrate` writes no row: a `restore`
//! finds the engines of a new installation empty.

use std::collections::HashSet;
use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get, job};
use crate::writer::Lane;
use crate::{Error, pg_error};

/// What one epoch adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    /// The bodies whose id the record did not hold before the epoch.
    pub events: u64,
    /// The relays of its copies. One that the row names already changes nothing, but the whole list is written
    /// again: the writer leaves it out (`relays`).
    pub relays: Vec<i32>,
    /// The insert day, a day number, and the seal time.
    pub insert_day: u16,
    pub at: SystemTime,
}

/// Adds an epoch of `lane`; the first one makes the row. The two day counts are of `insert_day` and of the day before it: an
/// epoch of the next day moves them, and one of an earlier day, after the clock of the host was set back, starts them
/// again.
pub async fn add(c: &impl GenericClient, lane: Lane, e: &Added) -> Result<(), Error> {
    let bigint = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    c.execute(
        "INSERT INTO seen AS s (lane, events, relays, since, insert_day, events_of_day, events_before) \
         VALUES ($5, $1, ARRAY(SELECT DISTINCT r FROM unnest($2::integer[]) r ORDER BY r), $3, $4, $1, 0) \
         ON CONFLICT (lane) DO UPDATE SET \
           events = s.events + EXCLUDED.events, \
           relays = CASE WHEN cardinality(EXCLUDED.relays) = 0 THEN s.relays ELSE \
             ARRAY(SELECT r FROM unnest(s.relays) r UNION SELECT r FROM unnest(EXCLUDED.relays) r ORDER BY 1) END, \
           insert_day = EXCLUDED.insert_day, \
           events_of_day = EXCLUDED.events_of_day + CASE WHEN EXCLUDED.insert_day = s.insert_day THEN s.events_of_day ELSE 0 END, \
           events_before = CASE EXCLUDED.insert_day WHEN s.insert_day THEN s.events_before WHEN s.insert_day + 1 THEN s.events_of_day ELSE 0 END",
        &[
            &bigint(e.events),
            &e.relays,
            &e.at,
            &i32::from(e.insert_day),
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
    /// The relays that gave a copy, in either lane.
    pub relays: i32,
    /// The seal of the first epoch.
    pub since: SystemTime,
    /// The insert day of the newest epoch.
    pub insert_day: i32,
    /// The new events of `insert_day`, and of the day before it.
    pub events_of_day: i64,
    pub events_before: i64,
}

impl Seen {
    /// The new events of the insert day `day`: with no epoch since a midnight, the day of the row is not today.
    pub fn events_of(&self, day: i64) -> i64 {
        match day - i64::from(self.insert_day) {
            0 => self.events_of_day,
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
        "WITH newest AS (SELECT max(insert_day) AS insert_day FROM seen) \
         SELECT sum(events)::bigint, (SELECT count(DISTINCT r)::integer FROM seen, unnest(relays) AS r), min(since), \
           newest.insert_day, \
           sum(CASE WHEN s.insert_day = newest.insert_day THEN events_of_day ELSE 0 END)::bigint, \
           sum(CASE s.insert_day WHEN newest.insert_day THEN events_before WHEN newest.insert_day - 1 THEN events_of_day ELSE 0 END)::bigint \
         FROM seen AS s, newest GROUP BY newest.insert_day",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| {
        Ok(Seen {
            events: get(&r, 0, at)?,
            relays: get(&r, 1, at)?,
            since: get(&r, 2, at)?,
            insert_day: get(&r, 3, at)?,
            events_of_day: get(&r, 4, at)?,
            events_before: get(&r, 5, at)?,
        })
    })
    .transpose()
}

/// What collect has acknowledged, of one instant: the epochs, and the new events of the last insert days in them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acknowledged {
    /// The highest acknowledged epoch of any writer; 0 before the first one.
    pub last: u64,
    /// The epochs that a lane of collect holds open. One can be lower than `last`. The open block of an import is not here:
    /// the import can have stopped inside it, and then its bodies are stored and nobody acknowledges them.
    pub open: Vec<u64>,
    /// An import wrote in the last hour of the day (start value). Collect asks the record for each id that it does not know,
    /// and one that this import had not yet written then has come again after midnight, as a new one.
    is_import_near: bool,
    /// An import runs, or was cut or failed and has not ended since. It can have stopped inside a block: the bodies are
    /// stored then, and no epoch says so.
    is_import_open: bool,
    /// A lane of collect has acknowledged an epoch, whatever `lanes` say.
    has_collected: bool,
    /// The row of each lane: its newest insert day, and the new events of that day and of the day before it.
    lanes: Vec<(i32, i64, i64)>,
}

impl Acknowledged {
    /// The new events of the insert days after `day`, as collect has counted them; `None` when a lane has come further than
    /// its row tells, when an import wrote near the end of the day, and when nobody has counted them. A record that only
    /// imports have written has none while each of them has ended and none of their epochs is after the day.
    pub fn new_after(&self, day: u16) -> Option<u64> {
        // the number of an epoch is the millisecond of its seal
        let end = (u64::from(day) + 1) * 86_400_000;
        if self.is_import_open && self.last < end {
            return None;
        }
        if self.lanes.is_empty() {
            let is_whole = !self.has_collected && (1..end).contains(&self.last);
            return is_whole.then_some(0);
        }
        if self.is_import_near {
            return None;
        }
        let after = |of: i32| of > i32::from(day);
        let of_lane = |(insert_day, of_day, of_before): &(i32, i64, i64)| {
            let known = !after(insert_day - 2);
            known.then(|| {
                let of_day = if after(*insert_day) { *of_day } else { 0 };
                of_day + if after(insert_day - 1) { *of_before } else { 0 }
            })
        };
        let new: Option<i64> = self.lanes.iter().map(of_lane).sum();
        new.map(|new| u64::try_from(new).unwrap_or(0))
    }
}

/// One statement, so one instant: the transaction of an epoch writes its `batch` row, counts it here and closes it. `day`:
/// the insert day after which somebody asks for the new events.
pub async fn acknowledged(c: &impl GenericClient, day: u16) -> Result<Acknowledged, Error> {
    let at = "read what collect has acknowledged";
    // the number of an epoch is the millisecond of its seal
    let end = (i64::from(day) + 1) * 86_400_000;
    let row = c
        .query_one(
            "SELECT coalesce((SELECT max(epoch) FROM batch), 0), \
               ARRAY(SELECT epoch FROM open_epoch WHERE writer IN ('live', 'bulk') ORDER BY epoch), \
               ARRAY(SELECT insert_day FROM seen ORDER BY lane), ARRAY(SELECT events_of_day FROM seen ORDER BY lane), \
               ARRAY(SELECT events_before FROM seen ORDER BY lane), \
               EXISTS (SELECT 1 FROM batch WHERE epoch BETWEEN $1 AND $2 AND starts_with(writer, 'import:')), \
               EXISTS (SELECT 1 FROM batch WHERE writer IN ('live', 'bulk')), \
               EXISTS (SELECT 1 FROM job WHERE starts_with(name, 'import:') AND state IN ('running', 'failed'))",
            &[&(end - 3_600_000), &end],
        )
        .await
        .map_err(pg_error(at))?;
    let number = |n: i64| u64::try_from(n).unwrap_or(0);
    let open: Vec<i64> = get(&row, 1, at)?;
    let days: Vec<i32> = get(&row, 2, at)?;
    let (of_day, of_before): (Vec<i64>, Vec<i64>) = (get(&row, 3, at)?, get(&row, 4, at)?);
    let lanes = days.into_iter().zip(of_day).zip(of_before);
    Ok(Acknowledged {
        last: number(get(&row, 0, at)?),
        open: open.into_iter().map(number).collect(),
        is_import_near: get(&row, 5, at)?,
        has_collected: get(&row, 6, at)?,
        is_import_open: get(&row, 7, at)?,
        lanes: lanes
            .map(|((insert_day, of), before)| (insert_day, of, before))
            .collect(),
    })
}

/// The events that the record has got (`counted`). A removal does not lower it, but for an import that is undone, by the
/// events that went with it, and a restore, which counts the record.
pub async fn stored(c: &impl GenericClient) -> Result<Option<u64>, Error> {
    let all = counted(c).await?;
    Ok(all.map(|n| u64::try_from(n).unwrap_or(0)))
}

/// The sum of the events of `seen`, of those that each import brought new, and of what each restore and each undone
/// import found more or less than these say (`job::RECOUNT`). `None` with no row of any.
pub(crate) async fn counted(c: &impl GenericClient) -> Result<Option<i64>, Error> {
    let at = "read how many events the record has got";
    let row = c
        .query_one(
            "SELECT (SELECT sum(events) FROM seen)::bigint, \
               (SELECT sum(coalesce((checkpoint -> 'events' ->> 'new')::bigint, 0) \
                         + coalesce((checkpoint ->> 'new_before')::bigint, 0)) \
                FROM job WHERE name ~ '^import:[0-9]+$' AND checkpoint ? 'started_ms')::bigint, \
               (SELECT sum((args ->> 'events')::bigint) FROM job WHERE name = $1)::bigint",
            &[&job::RECOUNT],
        )
        .await
        .map_err(pg_error(at))?;
    let of: [Option<i64>; 3] = [get(&row, 0, at)?, get(&row, 1, at)?, get(&row, 2, at)?];
    Ok(of.into_iter().flatten().reduce(i64::saturating_add))
}
