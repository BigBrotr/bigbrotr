//! `status_hour`: one row an hour of what the status page draws over time, and the growth of the ClickHouse tables in
//! the last 7 days, with which `DiskLow` and `status` count down (docs/spec/flow.md#hours). maintain writes it at its
//! tick; the read needs PostgreSQL alone, so both stand while ClickHouse is down.

use std::time::{Duration, SystemTime};

use bigbrotr_core::unix_ms;
use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, pg_error};

const HOUR_MS: i64 = 3_600_000;
const DAY: Duration = Duration::from_secs(86_400);
/// The hours before the newest one whose rows stay: 400 days.
const KEEP: i32 = 400 * 24;
/// The growth is measured over at least this span.
const SPAN: Duration = Duration::from_secs(7 * 86_400);
/// The growth reads the hours of so many days before the newest one: a maintain that was stopped for a week or less
/// still has a reading of 7 days before.
const GROWTH_HOURS: i32 = 14 * 24;
/// A newest reading older than this is no reading of the last 7 days: maintain does not tick.
const FRESH: Duration = Duration::from_secs(2 * 86_400);

/// What maintain saw at the first tick of an hour. A sample (`disk_free`, `memory`) that this tick has not is of the first
/// later one that has it, and `delay_ms` is the highest of all ticks (`fill`); `None`: no tick of the hour had it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hour {
    pub at: SystemTime,
    /// The bytes on disk of the active parts of every ClickHouse table.
    pub tables: u64,
    /// The free bytes of the volume.
    pub disk_free: Option<u64>,
    /// The bytes of memory that collect uses.
    pub memory: Option<u64>,
    /// The events that collect has written since its first start: two hours in a row give those of the first.
    pub events: Option<u64>,
    /// From the receipt of a live event to its row in ClickHouse, the 95th percentile of the minute before a tick.
    pub delay_ms: Option<u64>,
}

/// What the row of an hour has of its samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Samples {
    disk_free: bool,
    memory: bool,
    delay_ms: Option<u64>,
}

/// One reading of the size of the tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub at: SystemTime,
    pub bytes: u64,
}

impl Samples {
    /// Those of the row after `fill` with `hour`.
    pub fn with(self, hour: &Hour) -> Samples {
        Samples {
            disk_free: self.disk_free || hour.disk_free.is_some(),
            memory: self.memory || hour.memory.is_some(),
            delay_ms: self.delay_ms.max(hour.delay_ms),
        }
    }
}

/// The UTC hour of a time, hours since 1970-01-01.
pub fn hour_of(at: SystemTime) -> i32 {
    i32::try_from(unix_ms(at).div_euclid(HOUR_MS)).unwrap_or(i32::MAX)
}

fn bigint(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Writes the row of the UTC hour of `h.at`, unless that hour has one, and with a new row removes those more than
/// `KEEP` hours before it. Returns whether it wrote the row.
pub async fn put(c: &impl GenericClient, h: &Hour) -> Result<bool, Error> {
    let at = "write the row of an hour";
    let row = c
        .query_one(
            "WITH new AS (INSERT INTO status_hour (hour, at, tables, disk_free, memory, events, delay_ms) \
               VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (hour) DO NOTHING RETURNING hour), \
             old AS (DELETE FROM status_hour WHERE hour < (SELECT hour FROM new) - $8::integer) \
             SELECT count(*) = 1 FROM new",
            &[
                &hour_of(h.at),
                &h.at,
                &bigint(h.tables),
                &h.disk_free.map(bigint),
                &h.memory.map(bigint),
                &h.events.map(bigint),
                &h.delay_ms.map(bigint),
                &KEEP,
            ],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Gives the row of the hour of `h.at` the samples that it does not have, and the delay where it is higher: one slow minute
/// is what a person looks for. Its size of the tables and its count of events stay those of the first tick: an hour is
/// counted from there.
pub async fn fill(c: &impl GenericClient, h: &Hour) -> Result<(), Error> {
    c.execute(
        "UPDATE status_hour SET disk_free = coalesce(disk_free, $2), memory = coalesce(memory, $3), \
         delay_ms = greatest(delay_ms, $4) WHERE hour = $1",
        &[
            &hour_of(h.at),
            &h.disk_free.map(bigint),
            &h.memory.map(bigint),
            &h.delay_ms.map(bigint),
        ],
    )
    .await
    .map_err(pg_error("add the samples of an hour"))?;
    Ok(())
}

/// The rows from the hour `from` on, the oldest first.
pub async fn list(c: &impl GenericClient, from: i32) -> Result<Vec<Hour>, Error> {
    let at = "read the rows of the hours";
    let rows = c
        .query(
            "SELECT at, tables, disk_free, memory, events, delay_ms FROM status_hour WHERE hour >= $1 ORDER BY hour",
            &[&from],
        )
        .await
        .map_err(pg_error(at))?;
    let whole = |n: i64| u64::try_from(n).unwrap_or(0);
    rows.iter()
        .map(|r| {
            Ok(Hour {
                at: get(r, 0, at)?,
                tables: whole(get(r, 1, at)?),
                disk_free: get::<Option<i64>>(r, 2, at)?.map(whole),
                memory: get::<Option<i64>>(r, 3, at)?.map(whole),
                events: get::<Option<i64>>(r, 4, at)?.map(whole),
                delay_ms: get::<Option<i64>>(r, 5, at)?.map(whole),
            })
        })
        .collect()
}

/// The first reading of each UTC day, the oldest first, of the days that the growth at `now` reads. A merge moves the
/// size within an hour by more than comes in, so the hours of a day say nothing of its growth. The days are counted back
/// from the newest row up to `now`: one that a clock ahead of the time wrote stays for up to 400 days.
pub async fn readings(c: &impl GenericClient, now: SystemTime) -> Result<Vec<Reading>, Error> {
    let at = "read the sizes of the tables by day";
    let rows = c
        .query(
            "SELECT DISTINCT ON (hour / 24) at, tables FROM status_hour \
             WHERE at <= $2 AND hour >= (SELECT max(hour) FROM status_hour WHERE at <= $2) - $1::integer \
             ORDER BY hour / 24, hour",
            &[&GROWTH_HOURS, &now],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Reading {
                at: get(r, 0, at)?,
                bytes: u64::try_from(get::<i64>(r, 1, at)?).unwrap_or(0),
            })
        })
        .collect()
}

/// The growth in bytes a day at `now`, from `readings` in time order (docs/spec/flow.md#growth): from the newest reading
/// that is at least 7 days before the last one, the bytes added between each two readings in a row over the time
/// between them. Two readings between which the tables shrank are left out: something left the record or a compaction ran, and
/// what it freed does not say what comes in. `None` while the readings do not span 7 days, and when the last one is
/// older than 2 days.
pub fn growth(readings: &[Reading], now: SystemTime) -> Option<u64> {
    // A reading after `now` was written before the clock was set back.
    let readings: Vec<&Reading> = readings.iter().filter(|r| r.at <= now).collect();
    let last = readings.last()?;
    let from = last.at.checked_sub(SPAN)?;
    if now.duration_since(last.at).is_ok_and(|age| age > FRESH) {
        return None;
    }
    let first = readings.iter().rposition(|r| r.at <= from)?;
    let (mut bytes, mut time) = (0_u128, Duration::ZERO);
    for pair in readings[first..].windows(2) {
        let [a, b] = pair else { continue };
        if let (Some(added), Ok(span)) = (b.bytes.checked_sub(a.bytes), b.at.duration_since(a.at)) {
            bytes += u128::from(added);
            time += span;
        }
    }
    let per_day = bytes
        .saturating_mul(DAY.as_millis())
        .checked_div(time.as_millis());
    Some(u64::try_from(per_day.unwrap_or(0)).unwrap_or(u64::MAX))
}

impl Coordination {
    /// The first tick of a UTC hour writes its row, a later one writes nothing. `true` for the call that wrote it.
    pub async fn put_hour(&self, hour: &Hour) -> Result<bool, Error> {
        self.run(Again::Always, |c| async move {
            let written = put(&c, hour).await;
            (c, written)
        })
        .await
    }

    /// A later tick of the hour adds its samples to the row (`fill`).
    pub async fn fill_hour(&self, hour: &Hour) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let filled = fill(&c, hour).await;
            (c, filled)
        })
        .await
    }

    /// The rows of the hours from `from` on, the oldest first; an hour in which maintain or ClickHouse was down has none.
    pub async fn hours(&self, from: i32) -> Result<Vec<Hour>, Error> {
        self.run(Again::Always, |c| async move {
            let hours = list(&c, from).await;
            (c, hours)
        })
        .await
    }

    /// The growth of the ClickHouse tables in the last 7 days at `now`, bytes a day (`growth`): what `DiskLow` and
    /// `disk.days_to_history_guard` of `status` count with.
    pub async fn growth_per_day(&self, now: SystemTime) -> Result<Option<u64>, Error> {
        let readings = self
            .run(Again::Always, |c| async move {
                let readings = readings(&c, now).await;
                (c, readings)
            })
            .await?;
        Ok(growth(&readings, now))
    }
}
