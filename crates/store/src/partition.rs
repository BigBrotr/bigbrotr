//! The partitions of the record, of `events` and of `copy_changes`: one for each month of `created_at` from 2020 to
//! 2039, one for all time before and one for all after, and one for the kinds of `STANDING`, whatever their time. So a
//! removal of old months drops whole partitions and takes no name, no list of people or relays and no request to delete.
//!
//! This is the one place that works a partition out. A statement names one by the `_partition_id` of its rows, never by
//! a range of `created_at`: the seconds of a month are in two partitions.

use std::collections::BTreeSet;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::Partition;

use crate::calendar::Month;
use crate::ops::bulk;
use crate::{Error, Store, ch_error};

/// The one partition of every `created_at` before 2020.
pub(crate) const BEFORE_2020: u32 = Partition::BEFORE_2020.value();
/// The one partition of every `created_at` from 2040.
pub(crate) const FROM_2040: u32 = Partition::FROM_2040.value();
/// The one partition of the kinds of `STANDING`.
pub const OF_STANDING: u32 = 2;

/// The partition of an event of `kind`, as the `PARTITION BY` of both tables works it out.
pub fn partition(kind: Kind, created_at: u64) -> u32 {
    if STANDING.contains(&kind) {
        OF_STANDING
    } else {
        Partition::of(created_at).value()
    }
}

/// The month whose events the partition `p` has; `None` for the three that are no month.
pub(crate) fn month(p: u32) -> Option<Month> {
    (p > OF_STANDING).then(|| Month::of_value(p))
}

/// The place of the partition `p` in a list: by time, and after every time the one that has all.
pub fn place(p: u32) -> u32 {
    match p {
        FROM_2040 => u32::MAX - 1,
        OF_STANDING => u32::MAX,
        _ => p,
    }
}

/// The name of a partition: `2026-03`, `before 2020`, `from 2040`, or the kinds of the one that has all their times.
pub fn name(p: u32) -> String {
    match p {
        BEFORE_2020 => "before 2020".to_owned(),
        FROM_2040 => "from 2040".to_owned(),
        OF_STANDING => {
            let [first @ .., last] = STANDING.map(|k| k.0.to_string());
            format!("kinds {} and {last}", first.join(", "))
        }
        _ => Month::of_value(p).to_string(),
    }
}

/// The name of a partition in a sentence: `March 2026`, and as `name` for one that is no month.
pub(crate) fn words(p: u32) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let of_year = |m: Month| {
        let of = usize::try_from(m.value() % 100).ok()?.checked_sub(1)?;
        Some(format!("{} {}", MONTHS.get(of)?, m.value() / 100))
    };
    month(p).and_then(of_year).unwrap_or_else(|| name(p))
}

/// The rows of the partition `p`, as a filter of any table that has the partitions of the record.
pub fn only(p: u32) -> String {
    format!("_partition_id = '{p}'")
}

/// The rows of `partitions`, as `only`.
pub fn any_of(partitions: impl IntoIterator<Item = u32>) -> String {
    let each: BTreeSet<u32> = partitions.into_iter().collect();
    let each: Vec<String> = each.iter().map(|p| format!("'{p}'")).collect();
    format!("_partition_id IN ({})", each.join(", "))
}

/// The months of `created_at` that `table`, one of the record, has rows of, the oldest first: those with a partition of
/// their own, and those of which it has events of `STANDING` alone.
pub async fn months(store: &Store, table: &str) -> Result<Vec<Partition>, Error> {
    let at = || ch_error(format!("read the months of {table}"));
    let ch = bulk::limited(store.clickhouse());
    let held: Vec<u32> = ch
        .query(
            "SELECT DISTINCT toUInt32(partition_id) FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active AND rows > 0",
        )
        .bind(table)
        .fetch_all()
        .await
        .map_err(at())?;
    let mut months: BTreeSet<Partition> = held.iter().filter_map(|p| Partition::new(*p)).collect();
    if held.contains(&OF_STANDING) {
        // By the day, and the times with no month as one day each: a stranger chooses `created_at`, and the days of every
        // u64 are more than a set holds.
        let (first, last) = (
            *Partition::BEFORE_2020.seconds().end(),
            Partition::FROM_2040.start(),
        );
        let days: Vec<u64> = ch
            .query(&format!(
                "SELECT DISTINCT toUInt64(intDiv(least(greatest(created_at, {first}), {last}), 86400)) FROM {table} WHERE {}",
                only(OF_STANDING)
            ))
            .fetch_all()
            .await
            .map_err(at())?;
        months.extend(days.into_iter().map(|day| Partition::of(day * 86_400)));
    }
    let mut months: Vec<Partition> = months.into_iter().collect();
    months.sort_unstable_by_key(|month| month.start());
    Ok(months)
}

#[cfg(test)]
mod tests;
