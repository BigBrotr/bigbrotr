//! `bigbrotr.status.hours/1` (docs/spec/api.md#res-status-hours): the hourly rows of maintain, by hour or by day.

use std::time::SystemTime;

use bigbrotr_core::doc::{Last, Link, StatusHour, StatusHoursDoc, StatusHoursFormat};
use bigbrotr_core::unix_ms;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::status_hour::{Hour, hour_of};

use crate::{Query, ReadError};

const HOUR_MS: i64 = 3_600_000;

/// The periods of an answer: how many at most, the hours of one, and the hours from 1970-01-01 back to the start of the
/// one that holds it.
struct Span {
    periods: i32,
    hours: i32,
    back: i32,
}

impl Span {
    fn of(last: Last) -> Span {
        let (periods, hours, back) = match last {
            Last::Day => (24, 1, 0),
            Last::Month => (30, 24, 0),
            // 1970-01-01 was a Thursday, and a week starts on Monday
            Last::All => (28, 336, 72),
        };
        Span {
            periods,
            hours,
            back,
        }
    }

    fn period(&self, hour: i32) -> i32 {
        (hour + self.back).div_euclid(self.hours)
    }

    /// The first hour of a period.
    fn start(&self, period: i32) -> i32 {
        period * self.hours - self.back
    }

    /// The first hour of the oldest period that an answer at `now` can have.
    fn oldest(&self, now: SystemTime) -> i32 {
        self.start(self.period(hour_of(now)) - self.periods + 1)
    }
}

impl Query {
    /// From PostgreSQL alone, as `status`. The rows are written once an hour, so the period of now ends with the count of
    /// this moment.
    pub async fn status_hours(
        c: &mut Coordination,
        last: Last,
        now: SystemTime,
    ) -> Result<StatusHoursDoc, ReadError> {
        let rows = c.hours(Span::of(last).oldest(now)).await?;
        let events = c.events_seen().await?;
        Ok(document(&rows, events, last, now))
    }
}

/// The document of `rows`, which are in the order of their hours. `seen`: the events that collect has written up to `now`.
fn document(rows: &[Hour], seen: Option<u64>, last: Last, now: SystemTime) -> StatusHoursDoc {
    let span = Span::of(last);
    let of = |row: &Hour| span.period(hour_of(row.at));
    let newest = span.period(hour_of(now));
    // fewer events than in a row before it: a clock ahead of the time wrote the row, earlier than its hour says
    let mut most = None;
    let rows: Vec<&Hour> = rows
        .iter()
        .filter(|row| {
            let is_in_time = row.events >= most;
            most = most.max(row.events);
            is_in_time
        })
        .collect();
    // a time before the first row had no installation: it is no gap
    let first = rows.first().map_or(newest, |row| of(row)).min(newest);
    StatusHoursDoc {
        format: StatusHoursFormat::V1,
        as_of_ms: unix_ms(now),
        last,
        from_ms: i64::from(span.start(first)) * HOUR_MS,
        step_ms: i64::from(span.hours) * HOUR_MS,
        items: (first..=newest)
            .map(|period| {
                let own = rows.iter().copied().filter(|row| of(row) == period);
                let end = if period < newest {
                    let to = span.start(period + 1);
                    let end = rows.iter().copied().find(|row| hour_of(row.at) == to);
                    end.or(own.clone().next_back())
                        .map(|row| (row.at, row.events))
                } else {
                    Some((now, seen))
                };
                item(own, end)
            })
            .collect(),
        links: match last {
            Last::Day => Link::to("/v1/status/hours"),
            last => Link::to("/v1/status/hours").word("last", &last),
        }
        .into(),
    }
}

/// The period of the rows `own`. `end`: the time and the count of events at its end.
fn item<'a>(
    own: impl Iterator<Item = &'a Hour> + Clone,
    end: Option<(SystemTime, Option<u64>)>,
) -> StatusHour {
    let last = own.clone().last();
    // The count of events goes up from the first start on, so two of its values give the events between them. An end of the
    // period with no row, as the start of the day on which the installation began, is the row of its own nearest to it.
    let ends = own.clone().next().zip(end);
    let ends = ends.filter(|(start, (end, _))| start.at < *end);
    let counted = ends.and_then(|(start, (end, events))| {
        // the row of the first hour is from before the first event, so it has no count
        let events = events?.checked_sub(start.events.unwrap_or(0))?;
        let hours = u32::try_from(hour_of(end) - hour_of(start.at)).ok()?;
        Some((events, hours))
    });
    StatusHour {
        events: counted.map(|(events, _)| events),
        events_hours: counted.map(|(_, hours)| hours),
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

    // Property: an hour has the events between its row and that of the hour after it, the hour of now those up to the count
    // of this moment, an hour with no row is null in every field, and a time before the first row has no item. Source of
    // truth: the rows here, counted by hand.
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
        let later = at(now) + Duration::from_secs(600);
        let doc = document(&rows, Some(74), Last::Day, later);
        let events: Vec<Option<u64>> = doc.items.iter().map(|item| item.events).collect();
        assert_eq!(events, [Some(15), None, None, Some(10), Some(4)]);
        assert_eq!(doc.items[4].events_hours, Some(0));
        // the first hour of an installation has the events since its first row, and none without a count
        let first = |seen| document(&rows[3..], seen, Last::Day, later).items;
        assert_eq!(first(Some(74)).len(), 1);
        assert_eq!(
            (first(Some(74))[0].events, first(None)[0].events),
            (Some(4), None)
        );
        assert_eq!(doc.items[2], StatusHour::default());
        assert_eq!(doc.from_ms, i64::from(now - 4) * HOUR_MS);
        assert_eq!(doc.step_ms, HOUR_MS);
        let last = doc.items[4];
        assert_eq!(
            (last.tables_bytes, last.disk_free_bytes),
            (Some(170), Some(9_930))
        );
    }

    // Property: a day has the events between two midnights, the day of now those up to the count of this moment, the
    // highest delay and memory and the lowest free space of its hours, and the last size of the tables. Source of truth: by hand.
    #[test]
    fn a_day_is_from_midnight_to_midnight() {
        let first = MIDNIGHT - 24;
        let mut rows: Vec<Hour> = (0..24)
            .map(|h| row(first + h, 100 + 10 * hour(h)))
            .collect();
        rows.extend([row(MIDNIGHT, 400), row(MIDNIGHT + 2, 450)]);
        let doc = document(&rows, Some(450), Last::Month, at(MIDNIGHT + 2));
        assert_eq!(doc.items.len(), 2);
        let [day, today] = doc.items[..] else {
            panic!("{doc:?}")
        };
        assert_eq!((day.events, today.events), (Some(300), Some(50)));
        assert_eq!((day.events_hours, today.events_hours), (Some(24), Some(2)));
        assert_eq!(day.disk_free_bytes, Some(10_000 - 330));
        assert_eq!(day.tables_bytes, Some(430));
        let most = |of: fn(u64) -> u64| (0..24).map(|h| of(100 + 10 * h)).max();
        assert_eq!(day.delay_p95_ms, most(|n| n % 11));
        assert_eq!(day.memory_bytes, most(|n| n % 7));
    }

    fn hour(h: i32) -> u64 {
        u64::try_from(h).unwrap()
    }

    // Property: maintain writes the row of the first hour of an installation before the first epoch of collect, with no
    // count; the events of that hour, and of its day, are those since then. Without a count of now they are not known.
    // Source of truth: docs/spec/api.md#res-status-hours, and the first row of an installation of 28 December 2026.
    #[test]
    fn the_row_before_the_first_event_is_a_start() {
        let first = MIDNIGHT + 9;
        let start = Hour {
            events: None,
            ..row(first, 0)
        };
        let later = |hour: i32| at(hour) + Duration::from_secs(600);
        let of = |rows: &[Hour], seen, last, now| -> Vec<Option<u64>> {
            let doc = document(rows, seen, last, now);
            doc.items.iter().map(|item| item.events).collect()
        };
        assert_eq!(of(&[start], Some(7), Last::Day, later(first)), [Some(7)]);
        assert_eq!(of(&[start], None, Last::Day, later(first)), [None]);
        let rows = [start, row(first + 1, 50)];
        let now = later(first + 1);
        assert_eq!(of(&rows, Some(74), Last::Day, now), [Some(50), Some(24)]);
        assert_eq!(of(&rows, Some(74), Last::Month, now), [Some(74)]);
    }

    // Property: a row that a clock ahead of the time wrote is no end and no start of a period, so no event is counted in
    // two of them; and after a clock that went back the events of the hours that come again are in one period, once.
    // Source of truth: the counts here, whose sum over the periods is never more than what collect wrote.
    #[test]
    fn a_wrong_clock_counts_no_event_twice() {
        let first = MIDNIGHT + 1;
        let ahead = [
            row(first, 10),
            row(first + 1, 30),
            row(first + 2, 60),
            // the clock said this hour while it was the first one
            row(first + 3, 12),
        ];
        let events = |rows: &[Hour], seen, now: i32| -> Vec<Option<u64>> {
            let doc = document(
                rows,
                Some(seen),
                Last::Day,
                at(now) + Duration::from_secs(60),
            );
            doc.items.iter().map(|item| item.events).collect()
        };
        assert_eq!(
            events(&ahead, 90, first + 3),
            [Some(20), Some(30), None, None]
        );
        // the clock went back from the third hour to the first one
        assert_eq!(events(&ahead[..3], 65, first), [Some(55)]);
    }

    // Property: the day on which an installation began has the events from its first row on, and a day whose next midnight
    // has no row those up to its last one; each says of how many hours they are. Source of truth: the rows here, counted by
    // hand.
    #[test]
    fn the_first_day_has_its_events() {
        let first = MIDNIGHT - 24;
        let rows = [
            // it began at 15:00
            row(first + 15, 0),
            row(first + 20, 90),
            row(MIDNIGHT, 130),
            row(MIDNIGHT + 20, 200),
            // nothing ran at the next midnight
            row(MIDNIGHT + 26, 210),
            row(MIDNIGHT + 27, 215),
        ];
        let doc = document(&rows, Some(215), Last::Month, at(MIDNIGHT + 27));
        let events = doc
            .items
            .iter()
            .map(|item| item.events.zip(item.events_hours));
        let events: Vec<Option<(u64, u32)>> = events.collect();
        assert_eq!(events, [Some((130, 9)), Some((70, 20)), Some((5, 1))]);
    }

    // Property: with no row there is one item, that of now, and it is null; the longest answer has 28 times two weeks, each
    // from a Monday on, and every one of them is inside the 400 days that the rows stay. Source of truth:
    // docs/spec/api.md#res-status-hours, and the calendar (2026-12-07 is a Monday).
    #[test]
    fn no_row_and_every_row() {
        let doc = document(&[], None, Last::Day, at(MIDNIGHT));
        assert_eq!(doc.items, [StatusHour::default()]);
        let monday = MIDNIGHT - 24;
        let from = Span::of(Last::All).oldest(at(MIDNIGHT + 5));
        // the two weeks of now began on 2026-11-30
        assert_eq!(from, monday - 168 - 27 * 336);
        let back = |now: i32| now - Span::of(Last::All).oldest(at(now));
        let most = (MIDNIGHT..MIDNIGHT + 336).map(back).max();
        assert!(most.unwrap() <= 400 * 24);
        let doc = document(&[row(from, 1)], None, Last::All, at(MIDNIGHT + 5));
        assert_eq!(doc.items.len(), 28);
        assert_eq!(doc.from_ms, i64::from(from) * HOUR_MS);
        assert_eq!(doc.step_ms, 336 * HOUR_MS);
    }
}
