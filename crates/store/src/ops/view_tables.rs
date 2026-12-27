//! The small tables that views of `sessions` and `checks` write at each insert (docs/spec/data.md#collect-span,
//! #session-span, #check-day), computed again from the rows of the two: for the rows that passed no view or whose rows
//! here were lost.

use std::time::{Duration, SystemTime};

use bigbrotr_core::unix_ms;

use super::bulk;
use super::rebuild::NO_DROP_LIMIT;
use crate::{Error, Store, ch_error, count};

/// The tables. A view of one is named `<table>_of_<its source>`.
pub(super) const TABLES: [&str; 3] = ["collect_span", "session_span", CHECK_DAY];

const CHECK_DAY: &str = "check_day";
/// The days that `check_day` keeps before today: its readers take 30, and a month goes as a whole.
const KEPT: Duration = Duration::from_secs(40 * 86_400);

/// Sends the `SELECT` of each of their views over every row of its source. Rows that are there already change nothing: a
/// value is the least or the greatest one, or a set. Under the limits of a job, and `sessions` one month of its key at a
/// time: the windows of all sessions together grow with the record, and their sum fails at that limit, also with its
/// spill. `check_day` gets the days that it keeps before `now`, one at a time for the same reason (`days`).
pub(super) async fn fill(ch: &crate::client::Client, now: SystemTime) -> Result<(), Error> {
    let ch = &bulk::limited(ch);
    let months: Vec<u32> = ch
        .query("SELECT DISTINCT toYYYYMM(started, 'UTC') AS month FROM sessions ORDER BY month")
        .fetch_all()
        .await
        .map_err(ch_error("read the months of sessions"))?;
    let months: Vec<String> = months
        .iter()
        .map(|m| format!("{{'sessions': 'toYYYYMM(started, \\'UTC\\') = {m}'}}"))
        .collect();
    for table in TABLES {
        let selects: Vec<(String, bool)> = ch
            .query(
                "SELECT as_select, toBool(endsWith(name, '_of_sessions')) FROM system.tables \
                 WHERE database = currentDatabase() AND engine = 'MaterializedView' AND startsWith(name, ?)",
            )
            .bind(format!("{table}_of_"))
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the views of {table}")))?;
        for (select, is_of_sessions) in selects {
            let insert = format!("INSERT INTO {table} {select}");
            let inserts = match is_of_sessions {
                true => months
                    .iter()
                    .map(|m| format!("{insert} SETTINGS additional_table_filters = {m}"))
                    .collect(),
                false if table == CHECK_DAY => days(now)
                    .map(|day| format!("{insert} SETTINGS additional_table_filters = {day}"))
                    .collect(),
                false => vec![insert],
            };
            for insert in inserts {
                ch.query_raw(&insert)
                    .execute()
                    .await
                    .map_err(ch_error(format!("fill {table}")))?;
            }
        }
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
/// their rows (docs/spec/data.md#check-day).
pub async fn trim_check_days(store: &Store, now: SystemTime) -> Result<u64, Error> {
    let ch = store.clickhouse();
    let months: Vec<String> = ch
        .query(
            "SELECT DISTINCT partition_id FROM system.parts WHERE database = currentDatabase() AND table = ? AND active \
             AND toUInt32(partition_id) < toYYYYMM(fromUnixTimestamp64Milli(?), 'UTC') ORDER BY partition_id",
        )
        .bind(CHECK_DAY)
        .bind(unix_ms(now - KEPT))
        .fetch_all()
        .await
        .map_err(ch_error("read the months of check_day"))?;
    for month in &months {
        ch.query(&format!(
            "ALTER TABLE {CHECK_DAY} DROP PARTITION ID '{month}' {NO_DROP_LIMIT}"
        ))
        .execute()
        .await
        .map_err(ch_error(format!("remove the month {month} of check_day")))?;
    }
    Ok(count(months.len()))
}
