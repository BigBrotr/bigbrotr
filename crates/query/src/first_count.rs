//! The first day of an installation: when its first numbers by day are there, and what answers until then
//! (docs/spec/web.md#first-day). The terminal, the documents and the pages take it from here.

use std::time::SystemTime;

use bigbrotr_core::doc::{FirstCount, Missing, Period};
use bigbrotr_core::unix_ms;
use bigbrotr_store::lookup::LookupError;

use crate::{Query, Rest};

pub(crate) const DAY_MS: i64 = 86_400_000;
pub(crate) const COUNTED_MS: i64 = FirstCount::AFTER_MIDNIGHT_MS;
/// The wait while the first day or month is being counted (start value).
pub(crate) const COUNTING_S: u32 = 300;
/// The command that counts what is stored, with no day closed.
const MEANWHILE: &str = "bigbrotr query '{}' --count --by kind";

/// The next time after `at_ms` at which the numbers of a day are there.
fn counted_at(at_ms: i64) -> i64 {
    let day = at_ms.saturating_sub(COUNTED_MS).div_euclid(DAY_MS);
    let next = day.saturating_add(1).saturating_mul(DAY_MS);
    next.saturating_add(COUNTED_MS)
}

/// For an installation whose record began at `began_ms`; `None`: it has none yet.
fn first_count(began_ms: Option<i64>, now_ms: i64) -> FirstCount {
    // the day of the start is closed at the midnight that ends it, whatever the time of the start
    let at = began_ms.map_or_else(
        || counted_at(now_ms),
        |began| (began.div_euclid(DAY_MS) + 1) * DAY_MS + COUNTED_MS,
    );
    wait(Period::Day, at, now_ms)
}

/// The numbers of the first `period` are there at `at`.
pub(crate) fn wait(period: Period, at: i64, now_ms: i64) -> FirstCount {
    let wait_ms = at.saturating_sub(now_ms);
    FirstCount {
        period,
        at_ms: (wait_ms > 0).then_some(at),
        in_s: match u32::try_from(wait_ms / 1_000) {
            Ok(wait) if wait_ms > 0 => wait.max(1),
            _ => COUNTING_S,
        },
        meanwhile: MEANWHILE.to_owned(),
        failed: None,
        missing: Missing::default(),
    }
}

impl Query {
    /// For an installation with no day in its statistics, or in one of `tables`; none of them named: in any.
    pub(crate) async fn first_count(
        &self,
        tables: &[&str],
        rest: Rest,
    ) -> Result<FirstCount, LookupError> {
        // both have a row for each run, and only the sum of the two says when the first event could come
        let sql = "SELECT toUnixTimestamp64Milli(min(at)) FROM (SELECT at FROM bigbrotr.config_log \
                   UNION ALL SELECT started AS at FROM bigbrotr.imports) HAVING count() > 0";
        let began: Vec<i64> = self.read(sql, "start of the record", rest).await?;
        let now_ms = unix_ms(SystemTime::now());
        let first = first_count(began.first().copied(), now_ms);
        Ok(self.or_failed(first, tables, None, rest).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2027-01-02 is day 20,820 since 1970 (`date -u -d 2027-01-02 +%s` / 86400).
    const MIDNIGHT: i64 = 20_820 * DAY_MS;
    const H: i64 = 3_600_000;

    // Property: the first count of a new record is at 00:30 UTC after the day of its start, also for a start in the first
    // half hour of a day; from then on the day is being counted. Source of truth: docs/spec/statistics.md#day-job (a day
    // closes at 00:15) and the calendar.
    #[test]
    fn the_first_day_is_counted_after_its_midnight() {
        let next = MIDNIGHT + DAY_MS + COUNTED_MS;
        for began in [MIDNIGHT, MIDNIGHT + 60_000, MIDNIGHT + 13 * H] {
            let of = first_count(Some(began), MIDNIGHT + 13 * H + 1_800_000);
            assert_eq!((of.at_ms, of.in_s), (Some(next), 11 * 3_600), "{began}");
        }
        let late = first_count(Some(MIDNIGHT), next);
        assert_eq!((late.at_ms, late.in_s), (None, COUNTING_S));
        let none = first_count(None, MIDNIGHT + 13 * H);
        assert_eq!(none.at_ms, Some(next));
    }

    // Property: from 00:30 on the day that ends next is the one of the calendar, and before it the one before. Source of
    // truth: the calendar, by hand.
    #[test]
    fn a_day_is_counted_half_an_hour_after_it_ends() {
        let next = MIDNIGHT + DAY_MS + COUNTED_MS;
        assert_eq!(counted_at(MIDNIGHT + COUNTED_MS), next);
        assert_eq!(counted_at(MIDNIGHT + DAY_MS - 1), next);
        assert_eq!(counted_at(MIDNIGHT + COUNTED_MS - 1), MIDNIGHT + COUNTED_MS);
    }
}
