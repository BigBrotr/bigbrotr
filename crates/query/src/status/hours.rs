//! `bigbrotr.status.hours/1` (docs/spec/api.md#res-status-hours): the hourly rows of maintain, by hour or by day.

use std::time::SystemTime;

use bigbrotr_core::doc::{Last, StatusHour, StatusHoursDoc, StatusHoursFormat};
use bigbrotr_core::unix_ms;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::status_hour::{Hour, hour_of};

use crate::{Query, ReadError};

const HOUR_MS: i64 = 3_600_000;

/// The periods of an answer at most, and the hours of one.
fn span(last: Last) -> (i32, i32) {
    match last {
        Last::Day => (24, 1),
        Last::Month => (30, 24),
        Last::All => (400, 24),
    }
}

/// The first hour of the oldest period that an answer at `now` can have.
fn oldest(last: Last, now: SystemTime) -> i32 {
    let (periods, hours) = span(last);
    (hour_of(now).div_euclid(hours) - periods + 1) * hours
}

impl Query {
    /// From PostgreSQL alone, as `status`.
    pub async fn status_hours(
        c: &mut Coordination,
        last: Last,
        now: SystemTime,
    ) -> Result<StatusHoursDoc, ReadError> {
        let rows = c.hours(oldest(last, now)).await?;
        Ok(document(&rows, last, now))
    }
}

/// The document of `rows`, which are in the order of their hours.
fn document(rows: &[Hour], last: Last, now: SystemTime) -> StatusHoursDoc {
    let (_, hours) = span(last);
    let period = |hour: i32| hour.div_euclid(hours);
    let newest = period(hour_of(now));
    // a time before the first row had no installation: it is no gap
    let first = rows.first().map_or(newest, |row| period(hour_of(row.at)));
    let first = first.min(newest);
    let start = |period: i32| i64::from(period) * i64::from(hours) * HOUR_MS;
    StatusHoursDoc {
        format: StatusHoursFormat::V1,
        as_of_ms: unix_ms(now),
        last,
        from_ms: start(first),
        step_ms: i64::from(hours) * HOUR_MS,
        items: (first..=newest)
            .map(|of| {
                let own = rows.iter().filter(|row| period(hour_of(row.at)) == of);
                item(own, rows, of * hours, (of < newest).then(|| (of + 1) * hours))
            })
            .collect(),
    }
}

/// The period that starts with the hour `from`: its `own` rows among `rows`. `to`: the first hour after it; `None` for
/// the period of now.
fn item<'a>(
    own: impl Iterator<Item = &'a Hour> + Clone,
    rows: &[Hour],
    from: i32,
    to: Option<i32>,
) -> StatusHour {
    // the count of events goes up from the first start on, so two of its values give the events between them
    let counted = |hour: i32| rows.iter().find(|row| hour_of(row.at) == hour)?.events;
    let last = own.clone().last();
    let end = match to {
        Some(to) => counted(to),
        None => last.filter(|row| hour_of(row.at) > from).and_then(|row| row.events),
    };
    StatusHour {
        events: counted(from).zip(end).and_then(|(from, to)| to.checked_sub(from)),
        delay_p95_ms: own.clone().filter_map(|row| row.delay_ms).max(),
        disk_free_bytes: own.clone().filter_map(|row| row.disk_free).min(),
        tables_bytes: last.map(|row| row.tables),
        memory_bytes: own.filter_map(|row| row.memory).max(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// 2026-12-08 00:00 UTC, in hours since 1970-01-01.
    const MIDNIGHT: i32 = 499_080;

    fn at(hour: i32) -> SystemTime {
        let hour = u64::try_from(hour).unwrap();
        SystemTime::UNIX_EPOCH + Duration::from_secs(hour * 3_600 + 5)
    }

    fn row(hour: i32, events: u64) -> Hour {
        Hour {
            at: at(hour),
            tables: 100 + events,
            disk_free: Some(10_000 - events),
            memory: Some(events % 7),
            events: Some(events),
            delay_ms: (events > 0).then_some(events % 11),
        }
    }

    // Property: an hour has the events between its row and that of the hour after it, the hour of now has none yet, an
    // hour with no row is null in every field, and a time before the first row has no item. Source of truth: the rows
    // here, counted by hand.
    #[test]
    fn an_hour_with_no_row_is_null() {
        let now = MIDNIGHT + 10;
        let rows = [
            row(now - 4, 10),
            row(now - 3, 25),
            // the hour now - 2 has no row
            row(now - 1, 60),
            row(now, 70),
        ];
        let doc = document(&rows, Last::Day, at(now));
        let events: Vec<Option<u64>> = doc.items.iter().map(|item| item.events).collect();
        assert_eq!(events, [Some(15), None, None, Some(10), None]);
        assert_eq!(doc.items[2], StatusHour::default());
        assert_eq!(doc.from_ms, i64::from(now - 4) * HOUR_MS);
        assert_eq!(doc.step_ms, HOUR_MS);
        let last = doc.items[4];
        assert_eq!(
            (last.tables_bytes, last.disk_free_bytes),
            (Some(170), Some(9_930))
        );
    }

    // Property: a day has the events between two midnights, the day of now those up to its newest row, the highest delay
    // and memory and the lowest free space of its hours, and the last size of the tables. Source of truth: by hand.
    #[test]
    fn a_day_is_from_midnight_to_midnight() {
        let first = MIDNIGHT - 24;
        let mut rows: Vec<Hour> = (0..24).map(|h| row(first + h, 100 + 10 * hour(h))).collect();
        rows.extend([row(MIDNIGHT, 400), row(MIDNIGHT + 2, 450)]);
        let doc = document(&rows, Last::Month, at(MIDNIGHT + 2));
        assert_eq!(doc.items.len(), 2);
        let [day, today] = doc.items[..] else {
            panic!("{doc:?}")
        };
        assert_eq!((day.events, today.events), (Some(300), Some(50)));
        assert_eq!(day.disk_free_bytes, Some(10_000 - 330));
        assert_eq!(day.tables_bytes, Some(430));
        let most = |of: fn(u64) -> u64| (0..24).map(|h| of(100 + 10 * h)).max();
        assert_eq!(day.delay_p95_ms, most(|n| n % 11));
        assert_eq!(day.memory_bytes, most(|n| n % 7));
    }

    fn hour(h: i32) -> u64 {
        u64::try_from(h).unwrap()
    }

    // Property: with no row there is one item, that of now, and it is null; the longest answer has 400 days. Source of
    // truth: docs/spec/api.md#res-status-hours.
    #[test]
    fn no_row_and_every_row() {
        let doc = document(&[], Last::Day, at(MIDNIGHT));
        assert_eq!(doc.items, [StatusHour::default()]);
        let from = oldest(Last::All, at(MIDNIGHT + 5));
        assert_eq!(from, MIDNIGHT - 399 * 24);
        let doc = document(&[row(from, 1)], Last::All, at(MIDNIGHT + 5));
        assert_eq!(doc.items.len(), 400);
    }
}
