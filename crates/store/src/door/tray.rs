//! The tray: what came in, by the day on which it was written. So a day is saved once and no month is read for it, and a day
//! goes when it is saved and nobody can need it any more.

use bigbrotr_core::time::Date;

use super::{COPY, EVENT, Removal, What, removals, remove};
use crate::pg::Again;
use crate::pg::rows::open_epoch;
use crate::{Error, Store, ch_error};

/// The tables of the record whose rows pass the tray, the copies before the events: an event stands nowhere without a copy
/// that was written first.
pub(crate) const OF_TRAY: [&str; 3] = ["copy_changes", "events", "readings"];

/// Writes into the tray of the day `to` what `table` has from the days `from` to `to`: what came there without the writers,
/// from a copy, so that the next copy of that day has it too. A second run writes the same rows.
pub(crate) async fn fill(store: &Store, table: &str, from: Date, to: Date) -> Result<(), Error> {
    let day = to.days();
    let (into, columns) = match table {
        "events" => (format!("({EVENT}, written)"), EVENT),
        "copy_changes" => (format!("({COPY}, written)"), COPY),
        _ => (String::new(), "*"),
    };
    let sql = format!(
        "INSERT INTO tray_{table} {into} SELECT {columns}, {day} FROM {table} WHERE insert_day BETWEEN {} AND {day}",
        from.days()
    );
    let done = store.job_query(&sql, "save.tray")?.execute().await;
    done.map_err(ch_error(format!("write rows of {table} into the tray")))
}

/// The days of the tray that are over, the oldest first: no insert can write there any more.
pub async fn days(store: &Store) -> Result<Vec<Date>, Error> {
    let sql = format!(
        "SELECT DISTINCT toInt64(partition) AS day FROM system.parts \
         WHERE database = currentDatabase() AND active AND table IN ('tray_{}') \
           AND day < toInt64(toDate(now('UTC'))) ORDER BY day",
        OF_TRAY.join("', 'tray_")
    );
    let days: Vec<i64> = (store.clickhouse().query(&sql).fetch_all().await)
        .map_err(ch_error("read the days of the tray"))?;
    let days: Vec<Date> = days.into_iter().map(Date::from_days).collect();
    if days.is_empty() {
        return Ok(days);
    }
    // After the days: a number that is taken now writes today. One of a writer that stopped is closed by the tick
    // (`Store::free_stopped_writers`), which writes what its block lacks.
    let open = store
        .postgres_run(Again::Always, open_epoch::lowest)
        .await?;
    Ok(days.into_iter().filter(|day| is_over(*day, open)).collect())
}

/// Whether no insert can write on `day` any more, with `open` the lowest number that is open: a number is at or above the
/// millisecond at which it was taken.
fn is_over(day: Date, open: Option<i64>) -> bool {
    open.is_none_or(|open| open >= day.start_ms() + 86_400_000)
}

/// Drops a day of the tray; `false` while something can still need it: a number that was taken before the end of the day is
/// open, a removal deletes its events, or it has events of an import that is undone: a copy of the day has them with no copy
/// of a relay, and is made anew when they are gone.
pub async fn drop_day(store: &Store, day: Date) -> Result<bool, Error> {
    let open = store
        .postgres_run(Again::Always, open_epoch::lowest)
        .await?;
    let mut going = removals(store).await?;
    going.retain(|r| r.done_at.is_none() && r.allowed_at.is_none());
    if !is_over(day, open) || going.iter().any(|r| r.deletes_at.is_some()) {
        return Ok(false);
    }
    let is_import = |r: &Removal| matches!(r.what, What::Import(_));
    if going.iter().any(is_import) && remove::has_undone(store, day).await? {
        return Ok(false);
    }
    // The events go first, so a stop between two leaves a copy of an event that is saved, and no event without one.
    for table in ["readings", "events", "copy_changes"] {
        let sql = format!(
            "ALTER TABLE tray_{table} DROP PARTITION {} SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0",
            day.days()
        );
        (store.clickhouse().query(&sql).execute().await)
            .map_err(ch_error(format!("drop a day of tray_{table}")))?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
