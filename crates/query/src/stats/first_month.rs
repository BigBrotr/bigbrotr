//! When a question of the job of the months has its first month (docs/spec/api.md#first-count).

use std::time::SystemTime;

use bigbrotr_core::doc::{FirstCount, NextJob, Period};
use bigbrotr_core::unix_ms;

use super::ask::{first_day, next_month};
use super::frame::{ByRun, Reads};
use crate::ReadError;
use crate::denominator::month_of;
use crate::first_count::{COUNTED_MS, DAY_MS, wait};

/// The job of the months, as maintain names it (docs/spec/code.md#maintain-jobs).
const MONTHLY: &str = "monthly";

/// What the wait follows from.
#[derive(Clone, Copy, Debug)]
struct FirstMonth {
    /// The last insert day of the table whose rows make a month due.
    cut: u16,
    /// That table has a row of a month that ended before this day.
    is_due: bool,
    /// The oldest `created_at` that history asks for; `u64::MAX`: it asks for none.
    since: u64,
    /// When maintain starts the job next, which is each day at one hour; `None`: it runs now, or nothing says when.
    job_ms: Option<i64>,
}

impl FirstMonth {
    /// The first run of the job that can count a month, for a request at `now_ms`.
    fn count(self, now_ms: i64) -> FirstCount {
        let month = month_of(self.cut);
        let start = |month| i64::from(first_day(month));
        // the insert day that makes a month due when it is closed
        let day = if self.is_due {
            self.cut.into()
        } else if u64::try_from(start(month) * DAY_MS / 1_000).is_ok_and(|s| self.since < s) {
            // each day of history can bring a month that ended
            now_ms.div_euclid(DAY_MS)
        } else {
            start(next_month(month))
        };
        let closed = (day + 1) * DAY_MS + COUNTED_MS;
        let hour = |job: i64| closed + (job - closed).rem_euclid(DAY_MS);
        wait(Period::Month, self.job_ms.map_or(closed, hour), now_ms)
    }
}

impl Reads<'_> {
    /// The refusal of a question whose table of `by` has no month yet; `is_rebuilding`: its months are computed again now.
    pub(super) async fn no_month(&self, by: ByRun, is_rebuilding: bool) -> ReadError {
        match self.first_month(by, is_rebuilding).await {
            Ok(Some(first)) => ReadError::NoStatistics(first),
            Ok(None) => self.no_statistics().await,
            Err(e) => e,
        }
    }

    /// `None`: no day is counted yet.
    async fn first_month(
        &self,
        by: ByRun,
        is_rebuilding: bool,
    ) -> Result<Option<FirstCount>, ReadError> {
        let days = [by.fed_by];
        let Ok(cut) = self.within(self.q.last_day(&days, self.rest)).await? else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT toUInt8(1) FROM bigbrotr.{} \
             WHERE ins <= {cut} AND day >= '{}' AND day < toStartOfMonth(toDate({cut})) LIMIT 1",
            by.fed_by, by.first
        );
        let ended: Vec<u8> = self.rows("months that ended", &sql, &[]).await?;
        let sql = "SELECT since FROM bigbrotr.config_log ORDER BY at DESC LIMIT 1";
        let since: Vec<u64> = self.rows("start of history", sql, &[]).await?;
        let next: Option<Vec<NextJob>> = self.q.of_maintain("next").await?;
        let mut next = next.into_iter().flatten().filter(|_| !is_rebuilding);
        let first = FirstMonth {
            cut,
            is_due: is_rebuilding || !ended.is_empty(),
            since: since.first().copied().unwrap_or(u64::MAX),
            job_ms: next.find(|next| next.job == MONTHLY).map(|job| job.at_ms),
        };
        Ok(Some(first.count(unix_ms(SystemTime::now()))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_count::COUNTING_S;

    // 2027-01-02 is day 20,820 since 1970 (`date -u -d 2027-01-02 +%s` / 86400).
    const MIDNIGHT: i64 = 20_820 * DAY_MS;
    const H: i64 = 3_600_000;

    // Property: a question of the months of an installation that counts its days waits for the first run of the job, at
    // 03:00 here, that can have a month: that of this day when a month that ended has rows; else that after the first day
    // of the next month, with no history or one that starts in this month; and that after this day when history can bring an
    // older month. Once the time has passed they are being counted. With no hour of the job it is half an hour after
    // midnight. Source of truth: docs/spec/statistics.md#monthly (a month runs at the first closed day after its end) and
    // the calendar.
    #[test]
    fn a_month_is_counted_after_its_end() {
        // 2027-01-02 is closed; it is 2027-01-03, 01:00 UTC.
        const NOW: i64 = MIDNIGHT + DAY_MS + H;
        let of = FirstMonth {
            cut: 20_820,
            is_due: false,
            since: u64::MAX,
            job_ms: Some(MIDNIGHT + DAY_MS + 3 * H),
        };
        let january = 1_798_761_600;
        // 2027-02-01 is day 20,850: it is closed on the day after it
        let first_of_february = Some(20_851 * DAY_MS + 3 * H);
        assert_eq!(of.count(NOW).at_ms, first_of_february);
        let in_january = FirstMonth {
            since: january,
            ..of
        };
        assert_eq!(in_january.count(NOW).at_ms, first_of_february);
        let in_december = FirstMonth {
            since: january - 1,
            ..of
        };
        let tomorrow = Some(MIDNIGHT + 2 * DAY_MS + 3 * H);
        assert_eq!(in_december.count(NOW).at_ms, tomorrow);

        let due = FirstMonth { is_due: true, ..of };
        let waits = due.count(NOW);
        assert_eq!((waits.at_ms, waits.in_s), (of.job_ms, 2 * 3_600));
        assert_eq!(waits.period, Period::Month);
        let runs = due.count(NOW + 2 * H);
        assert_eq!((runs.at_ms, runs.in_s), (None, COUNTING_S));
        let unknown = FirstMonth {
            job_ms: None,
            ..due
        };
        assert_eq!(unknown.count(NOW).at_ms, None);
        let at_once = unknown.count(NOW - H + 60_000);
        assert_eq!(at_once.at_ms, Some(NOW - H + COUNTED_MS));
    }
}
