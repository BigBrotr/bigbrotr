//! What the nights counted of the time from the one written in an event to the first relay that gave it live, to the second and
//! to the fifth; and which relay was the first. A night has each time as a step: it took so many milliseconds or fewer.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{Counts, DELAY, EVENTS, OverTime, Thing};

use super::{Night, Number, over_months, summed};
use crate::ReadError;
use crate::reader::Reader;

/// It came before the time that is written in it.
const AHEAD: u32 = 0;
/// More than a day.
const LONGER: u32 = u32::MAX;

/// Events by the step of their delay, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Delays(pub(crate) BTreeMap<u32, u64>);

impl Delays {
    fn add(&mut self, at_most: u32, events: u64) {
        *self.0.entry(at_most).or_default() += events;
    }

    pub(crate) fn events(&self) -> u64 {
        self.0.values().sum()
    }

    /// The step in which half of the events were there, in milliseconds. `None`: no event, or more than a day.
    fn half_ms(&self) -> Option<u32> {
        let half = self.events().div_ceil(2);
        let mut came = 0;
        let step = self.0.iter().find(|(_, events)| {
            came += **events;
            came >= half && half > 0
        });
        step.map(|(at_most, _)| *at_most)
            .filter(|at_most| *at_most != LONGER)
    }

    /// Half of the events were there within so many seconds.
    pub(crate) fn half_s(&self) -> Option<f64> {
        self.half_ms().map(|ms| f64::from(ms) / 1_000.0)
    }

    /// The events by their delay, in the steps of a page.
    pub(crate) fn counts(&self) -> Counts {
        // in seconds; a night has a step that ends at each of them
        const ENDS: [u32; 5] = [1, 5, 60, 3_600, 86_400];
        let between = |from: u32, to: u32| -> u64 {
            let steps = self.0.iter();
            let steps = steps.filter(|(at_most, _)| **at_most > from && **at_most <= to);
            steps.map(|(_, events)| events).sum()
        };
        let ahead = self.0.get(&AHEAD).copied().unwrap_or(0);
        let mut rows = vec![(Thing::Word("before its own time"), ahead)];
        let mut from = None;
        for end in ENDS {
            let after = from.unwrap_or(0) * 1_000;
            let range = Thing::Range(from.map(u64::from), Some(end.into()), Unit::Seconds);
            rows.push((range, between(after, end * 1_000)));
            from = Some(end);
        }
        let longer = self.0.get(&LONGER).copied().unwrap_or(0);
        rows.push((
            Thing::Range(from.map(u64::from), None, Unit::Seconds),
            longer,
        ));
        Counts::parts(EVENTS, rows, self.events())
    }
}

/// The delays of each month and of the 30 days.
#[derive(Debug, Default)]
pub(crate) struct ByTime {
    pub(crate) months: BTreeMap<u32, Delays>,
    pub(crate) in_30_days: Delays,
}

impl ByTime {
    /// Within how many seconds half of the events of each month were there.
    pub(crate) fn over_time(&self, day: Date) -> OverTime {
        let months = self.months.iter();
        let half = months.filter_map(|(month, of)| Some((*month, of.half_ms()?.into())));
        let seconds: Number = |sum| Some(num::float(sum.events) / 1_000.0);
        over_months(day, &summed(half), &[(DELAY, seconds)])
    }
}

impl Night {
    /// The days of `created_at` that are its "30 days".
    pub(super) fn last_days(&self) -> String {
        let day = self.newest.day;
        format!("day > {} AND day <= {day}", day.saturating_sub(30))
    }

    /// To the relay `nth`, 1, 2 or 5, of the events of `kind` or of any.
    pub(crate) async fn delays(
        &self,
        nth: u8,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<ByTime, ReadError> {
        let only = kind.map_or(String::new(), |kind| format!(" AND kind = {kind}"));
        let sql = format!(
            "SELECT month, at_most, toBool({}) AS is_new, toUInt64(sum(events)) FROM bigbrotr.delay_day \
             WHERE {} AND nth = {nth}{only} GROUP BY month, at_most, is_new HAVING sum(events) > 0",
            self.last_days(),
            self.all()
        );
        let rows: Vec<(u32, u32, bool, u64)> = db.rows("delays of the events", &sql).await?;
        let mut by = ByTime::default();
        for (month, at_most, is_new, events) in rows {
            by.months.entry(month).or_default().add(at_most, events);
            if is_new {
                by.in_30_days.add(at_most, events);
            }
        }
        Ok(by)
    }

    /// The events of the 30 days that the relay had, however they came.
    pub(crate) async fn new_on(&self, relay: u32, db: Reader<'_>) -> Result<u64, ReadError> {
        let sql = format!(
            "SELECT toUInt64(greatest(sum(events), 0)) FROM bigbrotr.relay_day WHERE relay_id = {relay} AND {} AND {}",
            self.last_days(),
            self.all()
        );
        let rows: Vec<u64> = db.rows("new events of a relay", &sql).await?;
        Ok(rows.first().copied().unwrap_or(0))
    }

    /// The events of the 30 days that each relay gave first, or the relay `of` alone.
    pub(crate) async fn first_relays(
        &self,
        of: Option<u32>,
        db: Reader<'_>,
    ) -> Result<HashMap<u32, Delays>, ReadError> {
        let only = of.map_or(String::new(), |relay| format!(" AND relay_id = {relay}"));
        let sql = format!(
            "SELECT relay_id, at_most, toUInt64(sum(events)) FROM bigbrotr.first_relay_day \
             WHERE {} AND {}{only} GROUP BY relay_id, at_most HAVING sum(events) > 0",
            self.last_days(),
            self.all()
        );
        let rows: Vec<(u32, u32, u64)> = db.rows("the first relay of the events", &sql).await?;
        let mut by: HashMap<u32, Delays> = HashMap::new();
        for (relay, at_most, events) in rows {
            by.entry(relay).or_default().add(at_most, events);
        }
        Ok(by)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(steps: &[(u32, u64)]) -> Delays {
        Delays(steps.iter().copied().collect())
    }

    // Property: a delay is the step in which the half of the events was there, and no number where that is more than a day.
    #[test]
    fn half_of_the_events_within() {
        for (steps, wanted) in [
            (&[][..], None),
            (&[(300, 1)], Some(0.3)),
            (&[(0, 3), (300, 1)], Some(0.0)),
            (&[(100, 1), (1_000, 1), (5_000, 1)], Some(1.0)),
            (&[(100, 1), (1_000, 1)], Some(0.1)),
            (&[(100, 1), (LONGER, 2)], None),
        ] {
            assert_eq!(of(steps).half_s(), wanted, "{steps:?}");
        }
    }

    // Property: each event stands in one row, and the rows are all events.
    #[test]
    fn each_event_has_one_row() {
        let steps = [0, 100, 1_000, 1_500, 5_000, 7_000, 86_400_000, LONGER];
        let counts = of(&steps.map(|step| (step, 1))).counts();
        let json = serde_json::to_value(&counts).expect("a list");
        let rows = json["rows"].as_array().expect("rows");
        let events: Vec<u64> = rows
            .iter()
            .filter_map(|row| row["events"].as_u64())
            .collect();
        assert_eq!(events, [1, 2, 2, 1, 0, 1, 1]);
        assert_eq!(counts.whole, Some(8));
    }
}
