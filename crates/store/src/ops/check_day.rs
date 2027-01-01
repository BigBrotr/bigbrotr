//! `check_day`, the small table that a view of `checks` writes at each insert, computed again from `checks`: for the rows
//! that passed no view or whose rows here were lost.

use std::time::{Duration, SystemTime};

use bigbrotr_core::unix_ms;

use super::bulk;
use super::rebuild::NO_DROP_LIMIT;
use crate::{Error, Store, ch_error, count};

pub(super) const TABLE: &str = "check_day";

/// The days that it keeps before today: its readers take 30, and a month goes as a whole.
const KEPT: Duration = Duration::from_secs(40 * 86_400);

/// Sends the `SELECT` of its view over the days that it keeps before `now`, one at a time (`days`), under the limits of a
/// job. Rows that are there already change nothing: a value is the least or the greatest one, or a set.
pub(crate) async fn fill(ch: &crate::client::Client, now: SystemTime) -> Result<(), Error> {
    let ch = &bulk::limited(ch);
    let select: String = ch
        .query("SELECT as_select FROM system.tables WHERE database = currentDatabase() AND name = 'check_day_of_checks'")
        .fetch_one()
        .await
        .map_err(ch_error("read the view of check_day"))?;
    for day in days(now) {
        ch.query_raw(&format!(
            "INSERT INTO {TABLE} {select} SETTINGS additional_table_filters = {day}"
        ))
        .execute()
        .await
        .map_err(ch_error("fill check_day"))?;
    }
    Ok(())
}

/// The filters of `checks` for the days that `check_day` keeps before `now`, one UTC day each: the runs of a day are one
/// row of every relay, and 40 days of 2,000 relays in one statement are over the memory of a job on a small machine.
fn days(now: SystemTime) -> impl Iterator<Item = String> {
    const DAY_MS: i64 = 86_400_000;
    let day_of = |t| unix_ms(t).div_euclid(DAY_MS);
    (day_of(now - KEPT)..=day_of(now)).map(|day| {
        let (from, to) = (day * DAY_MS, (day + 1) * DAY_MS);
        format!(
            "{{'checks': 'at >= fromUnixTimestamp64Milli({from}) AND at < fromUnixTimestamp64Milli({to})'}}"
        )
    })
}

/// Removes from `check_day` the months that ended `KEPT` before `now` or earlier, and returns how many: no reader takes
/// their rows.
pub async fn trim(store: &Store, now: SystemTime) -> Result<u64, Error> {
    let ch = store.clickhouse();
    let months: Vec<String> = ch
        .query(
            "SELECT DISTINCT partition_id FROM system.parts WHERE database = currentDatabase() AND table = ? AND active \
             AND toUInt32(partition_id) < toYYYYMM(fromUnixTimestamp64Milli(?), 'UTC') ORDER BY partition_id",
        )
        .bind(TABLE)
        .bind(unix_ms(now - KEPT))
        .fetch_all()
        .await
        .map_err(ch_error("read the months of check_day"))?;
    for month in &months {
        ch.query(&format!(
            "ALTER TABLE {TABLE} DROP PARTITION ID '{month}' {NO_DROP_LIMIT}"
        ))
        .execute()
        .await
        .map_err(ch_error(format!("remove the month {month} of check_day")))?;
    }
    Ok(count(months.len()))
}
