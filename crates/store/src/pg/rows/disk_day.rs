//! `disk_day`: the size of the ClickHouse tables, one reading per UTC day, and the growth of the last 7 days that
//! `DiskLow` and `status` count down with (docs/spec/flow.md#disk). maintain writes it at its tick; the read needs
//! PostgreSQL alone, so `status` gives the growth while ClickHouse is down.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, calendar, pg_error};

const DAY: Duration = Duration::from_secs(86_400);
/// The growth is measured over at least this span.
const SPAN: Duration = Duration::from_secs(7 * 86_400);
/// The days before the newest reading whose readings stay: a maintain that was stopped for a week or less still has a
/// reading of 7 days before.
const KEEP_DAYS: i32 = 14;
/// A newest reading older than this is no reading of the last 7 days: maintain does not tick.
const FRESH: Duration = Duration::from_secs(2 * 86_400);

/// One reading of the size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub at: SystemTime,
    pub bytes: u64,
}

/// Writes `bytes` as the reading of the UTC day of `at`, unless that day has one, and with a new reading removes those
/// more than `KEEP_DAYS` days before it. Returns whether it wrote the reading.
pub async fn put(c: &impl GenericClient, at: SystemTime, bytes: u64) -> Result<bool, Error> {
    let ms = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let row = c
        .query_one(
            "WITH new AS (INSERT INTO disk_day (day, at, bytes) VALUES ($1, $2, $3) \
               ON CONFLICT (day) DO NOTHING RETURNING day), \
             old AS (DELETE FROM disk_day WHERE day < (SELECT day FROM new) - $4::integer) \
             SELECT count(*) = 1 FROM new",
            &[
                &i32::from(calendar::day(ms)),
                &at,
                &i64::try_from(bytes).unwrap_or(i64::MAX),
                &KEEP_DAYS,
            ],
        )
        .await
        .map_err(pg_error("write the disk reading of a day"))?;
    get(&row, 0, "write the disk reading of a day")
}

/// Every reading, the oldest first.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Reading>, Error> {
    let at = "read the disk readings";
    let rows = c
        .query("SELECT at, bytes FROM disk_day ORDER BY day", &[])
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

/// The growth in bytes a day at `now`, from `readings` in time order (docs/spec/flow.md#disk): from the newest reading
/// that is at least 7 days before the last one, the bytes added between each two readings in a row over the time
/// between them. Two readings between which the tables shrank are left out: a prune, `keep` or a compaction ran, and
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
    /// maintain gives the bytes of the active parts of every ClickHouse table (`disk::partitions`) at `at`: the first
    /// tick of a UTC day writes them, a later one writes nothing. `true` for the call that wrote them.
    pub async fn put_disk_day(&self, at: SystemTime, bytes: u64) -> Result<bool, Error> {
        self.run(Again::Always, |c| async move {
            let written = put(&c, at, bytes).await;
            (c, written)
        })
        .await
    }

    /// The growth of the ClickHouse tables in the last 7 days at `now`, bytes a day (`growth`): what `DiskLow` and
    /// `disk.days_to_history_guard` of `status` count with.
    pub async fn growth_per_day(&self, now: SystemTime) -> Result<Option<u64>, Error> {
        let readings = self
            .run(Again::Always, |c| async move {
                let readings = list(&c).await;
                (c, readings)
            })
            .await?;
        Ok(growth(&readings, now))
    }
}
