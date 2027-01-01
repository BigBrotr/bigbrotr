//! What the nights counted of pubkeys. Pubkeys of different days or kinds do not add up, so each question has its own table,
//! and the kind -1 is "any kind".

use std::collections::HashMap;

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{Counts, PUBKEYS};

use super::{Night, Sum, of_bits, summed, value};
use crate::ReadError;
use crate::reader::Reader;

/// So many days are "30 days" in the counts.
const DAYS: i64 = 30;

/// The pubkeys that signed between 2^(step / 4) and 2^((step + 1) / 4) events, and what they signed together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// The month, as a partition value; 0 for the 30 days.
    pub(crate) month: u32,
    pub(crate) step: u16,
    pub(crate) pubkeys: u64,
    pub(crate) events: u64,
}

impl Step {
    async fn read(what: &'static str, sql: &str, db: Reader<'_>) -> Result<Vec<Step>, ReadError> {
        let rows: Vec<(u32, u16, u64, u64)> = db.rows(what, sql).await?;
        let step = |(month, step, pubkeys, events)| Step {
            month,
            step,
            pubkeys,
            events,
        };
        Ok(rows.into_iter().map(step).collect())
    }

    pub(crate) fn pubkeys(steps: &[Step]) -> u64 {
        steps.iter().map(|one| one.pubkeys).sum()
    }

    /// The pubkeys by how many events they signed, each row twice the one before.
    pub(crate) fn by_events(steps: &[Step]) -> Counts {
        let all = summed(
            steps
                .iter()
                .map(|one| (u32::from(one.step) / 4 + 1, one.pubkeys)),
        );
        let row = |sum: &Sum| (of_bits(sum.of, 1, Unit::Count), sum.events);
        Counts::parts(PUBKEYS, all.iter().map(row).collect(), Step::pubkeys(steps))
    }

    /// The share of all events of `steps` that the first `n` pubkeys signed. In the step where the last of them is, each pubkey
    /// counts with the average of the step; `None` with no event.
    pub(crate) fn share_of_first(steps: &[Step], n: u64) -> Option<f64> {
        let mut steps = steps.to_vec();
        steps.sort_by_key(|one| std::cmp::Reverse(one.step));
        let all: u64 = steps.iter().map(|one| one.events).sum();
        let (mut left, mut signed) = (n, 0.0);
        for one in steps.iter().filter(|one| one.pubkeys > 0) {
            let taken = left.min(one.pubkeys);
            signed += num::float(one.events) * num::float(taken) / num::float(one.pubkeys);
            left -= taken;
        }
        (all > 0).then(|| signed / num::float(all))
    }
}

/// The pubkeys that signed an event in a month, by the month of their first one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cohort {
    pub(crate) month: u32,
    pub(crate) first: u32,
    /// They signed one in the month before too.
    pub(crate) went_on: bool,
    pub(crate) pubkeys: u64,
}

impl Night {
    /// The rows of a table of "30 days" that are its state now: those of the month of the day.
    pub(super) fn of_30_days(&self) -> String {
        format!("month = {} AND {}", value(self.day()), self.all())
    }

    /// The state 30 days before; `None`: the first count is of a later day.
    pub(crate) fn a_month_ago(&self) -> Option<Night> {
        self.at(Date::from_days(self.day().days() - DAYS))
    }

    /// The pubkeys of each month by how many events they signed, of `kind` or of any.
    pub(crate) async fn volume(
        &self,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<Vec<Step>, ReadError> {
        self.steps("pubkey_volume", "month", &self.all(), kind, db)
            .await
    }

    /// The same of the 30 days.
    pub(crate) async fn volume_30_days(
        &self,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<Vec<Step>, ReadError> {
        self.steps(
            "pubkeys_30_days",
            "toUInt32(0)",
            &self.of_30_days(),
            kind,
            db,
        )
        .await
    }

    /// The pubkeys of the newest follow lists by how many follow each, at the end of each month and now: `events` are the
    /// follows.
    pub(crate) async fn followers(&self, db: Reader<'_>) -> Result<Vec<Step>, ReadError> {
        let sql = format!(
            "SELECT month, step, toUInt64(sum(pubkeys)), toUInt64(greatest(sum(follows), 0)) FROM bigbrotr.pubkey_followers \
             WHERE {} GROUP BY month, step HAVING sum(pubkeys) > 0 ORDER BY month, step",
            self.all()
        );
        Step::read("pubkeys by their followers", &sql, db).await
    }

    async fn steps(
        &self,
        table: &str,
        month: &str,
        rows: &str,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<Vec<Step>, ReadError> {
        let kind = kind.map_or(-1, i32::from);
        let sql = format!(
            "SELECT {month} AS of, step, toUInt64(sum(pubkeys)) AS n, toUInt64(greatest(sum(events), 0)) AS signed \
             FROM bigbrotr.{table} WHERE {rows} AND kind = {kind} GROUP BY of, step HAVING sum(pubkeys) > 0 ORDER BY of, step"
        );
        Step::read("pubkeys by their events", &sql, db).await
    }

    pub(crate) async fn cohorts(&self, db: Reader<'_>) -> Result<Vec<Cohort>, ReadError> {
        let sql = format!(
            "SELECT month, first, month_before, toUInt64(sum(pubkeys)) FROM bigbrotr.pubkey_cohort WHERE {} \
             GROUP BY month, first, month_before HAVING sum(pubkeys) > 0 ORDER BY month, first, month_before",
            self.all()
        );
        let rows: Vec<(u32, u32, bool, u64)> =
            db.rows("pubkeys by their first month", &sql).await?;
        let cohort = |(month, first, went_on, pubkeys)| Cohort {
            month,
            first,
            went_on,
            pubkeys,
        };
        Ok(rows.into_iter().map(cohort).collect())
    }

    /// The pubkeys of the 30 days, of each kind.
    pub(crate) async fn pubkeys_by_kind(
        &self,
        db: Reader<'_>,
    ) -> Result<HashMap<u16, u64>, ReadError> {
        let sql = format!(
            "SELECT toUInt16(kind) AS of, toUInt64(sum(pubkeys)) FROM bigbrotr.pubkeys_30_days WHERE {} AND kind >= 0 \
             GROUP BY of HAVING sum(pubkeys) > 0",
            self.of_30_days()
        );
        let rows: Vec<(u16, u64)> = db.rows("pubkeys by kind", &sql).await?;
        Ok(rows.into_iter().collect())
    }

    /// All pubkeys that are counted; `None` when this was not counted.
    pub(crate) async fn pubkeys(&self, db: Reader<'_>) -> Result<Option<u64>, ReadError> {
        let sql = format!(
            "SELECT toUInt64(greatest(sum(pubkeys), 0)) FROM bigbrotr.pubkey_life WHERE {} HAVING count() > 0",
            self.all()
        );
        let rows: Vec<u64> = db.rows("all pubkeys", &sql).await?;
        Ok(rows.first().copied())
    }

    /// The pubkeys with no event in the last `silent` days, by the days from their first event to the last one: the number of
    /// bits of these days.
    pub(crate) async fn lives(
        &self,
        silent: u16,
        db: Reader<'_>,
    ) -> Result<Vec<(u8, u64)>, ReadError> {
        let sql = format!(
            "SELECT life, toUInt64(sum(pubkeys)) FROM bigbrotr.pubkey_life WHERE {} AND last < {} \
             GROUP BY life HAVING sum(pubkeys) > 0 ORDER BY life",
            self.all(),
            self.newest.day.saturating_sub(silent)
        );
        db.rows("pubkeys by their time", &sql).await
    }

    /// The events of each hour of the week, from Monday on, on average over the last `weeks` weeks.
    pub(crate) async fn hours(
        &self,
        kind: Option<u16>,
        weeks: u16,
        db: Reader<'_>,
    ) -> Result<Vec<u64>, ReadError> {
        let last = self.newest.day;
        let first = last.saturating_sub(7 * weeks - 1);
        let month = |day: u16| value(Date::from_days(day.into()));
        let only = kind.map_or(String::new(), |kind| format!(" AND kind = {kind}"));
        let sql = format!(
            "SELECT toUInt16(24 * (toDayOfWeek(toDate(day)) - 1) + hour) AS at, toUInt64(round(greatest(sum(events), 0) / {weeks})) \
             FROM bigbrotr.kind_hour WHERE {} AND month BETWEEN {} AND {} AND day BETWEEN {first} AND {last}{only} GROUP BY at",
            self.all(),
            month(first),
            month(last)
        );
        let rows: Vec<(u16, u64)> = db.rows("events by the hour", &sql).await?;
        let of = |at: u16| rows.iter().find(|(of, _)| *of == at).map_or(0, |(_, n)| *n);
        Ok((0..7 * 24).map(of).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_pubkeys_have_the_largest_steps() {
        let step = |step, pubkeys, events| Step {
            month: 0,
            step,
            pubkeys,
            events,
        };
        // 2 pubkeys with 300 events together, 10 with 80, 20 with 20
        let all = [step(0, 20, 20), step(28, 2, 300), step(12, 10, 80)];
        for (n, share) in [(0, 0.0), (1, 0.375), (2, 0.75), (7, 0.85), (1_000, 1.0)] {
            let found = Step::share_of_first(&all, n).expect("there are events");
            assert!((found - share).abs() < 1e-9, "{n}: {found}");
        }
        assert_eq!(Step::share_of_first(&[], 100), None);
    }
}
