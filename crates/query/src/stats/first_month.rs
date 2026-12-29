//! When a question of the job of the months has its first month (docs/spec/api.md#first-count).

use std::time::SystemTime;

use bigbrotr_core::doc::{FirstCount, MissingWord, NextJob, Period};
use bigbrotr_core::unix_ms;

use super::ask::{first_day, next_month};
use super::frame::{ByRun, Reads, State};
use crate::ReadError;
use crate::denominator::month_of;
use crate::failed;
use crate::first_count::{COUNTED_MS, DAY_MS, wait};

/// The job of the months, as maintain names it (docs/spec/code.md#maintain-jobs).
const MONTHLY: &str = "monthly";

/// The first and the last month, YYYYMM, that the job counts one by one: the time before is one month to it, that after has
/// no end, and no answer has an item of them.
const COUNTED: (u32, u32) = (202_001, 203_912);

/// Why an answer of whole months has no month, on an installation with events of one of those that it asked for.
#[derive(Clone, Debug)]
pub(super) enum NoMonth {
    /// None of them is counted yet: when the first one is.
    Until(FirstCount),
    /// None is ever counted by itself: they are not in `COUNTED`.
    Never,
}

impl NoMonth {
    /// The word of it for a part of a document that answers without it.
    pub(super) fn word(&self) -> MissingWord {
        match self {
            NoMonth::Until(first) => first.word(),
            NoMonth::Never => MissingWord::NotMeasured,
        }
    }
}

/// What the wait follows from.
#[derive(Clone, Copy, Debug)]
struct FirstMonth {
    /// The last insert day of the table whose rows make a month due.
    cut: u16,
    /// The first and the last month that were asked for.
    asked: (u32, u32),
    /// That table has a row of one of them that ended before this day.
    is_due: bool,
    /// The oldest `created_at` that history asks for; `u64::MAX`: it asks for none.
    since: u64,
    /// When maintain starts the job next, which is each day at one hour; `None`: it runs now, or nothing says when.
    job_ms: Option<i64>,
}

impl FirstMonth {
    /// The first run of the job that can count one of the months, for a request at `now_ms`.
    fn count(self, now_ms: i64) -> FirstCount {
        let (from, to) = self.asked;
        let month = month_of(self.cut);
        let start = |month| i64::from(first_day(month));
        // the months that history can bring and that ended begin before this one
        let ends = start(month.min(next_month(to))) * DAY_MS / 1_000;
        let is_older = from < month && u64::try_from(ends).is_ok_and(|s| self.since < s);
        // the insert day that makes a month due when it is closed
        let day = if self.is_due {
            self.cut.into()
        } else if is_older {
            // each day of history can bring one
            now_ms.div_euclid(DAY_MS)
        } else {
            start(next_month(month.max(from)))
        };
        let closed = (day + 1) * DAY_MS + COUNTED_MS;
        let hour = |job: i64| closed + (job - closed).rem_euclid(DAY_MS);
        wait(Period::Month, self.job_ms.map_or(closed, hour), now_ms)
    }
}

impl Reads<'_> {
    /// The refusal of a question whose table of `by` never ended a run; `is_rebuilding`: its months are computed now.
    pub(super) async fn no_month(
        &self,
        (table, by): (&str, ByRun),
        is_rebuilding: bool,
    ) -> ReadError {
        let first = match self.first_month(by, COUNTED, is_rebuilding).await {
            Ok(Some(first)) => first,
            Ok(None) => return self.no_statistics(&[table, by.fed_by]).await,
            Err(e) => return e,
        };
        match self.within(self.q.or_failed(first, &[table])).await {
            Ok(first) => ReadError::NoStatistics(first),
            Err(e) => e,
        }
    }

    /// Why `table` of `by`, in the state `state`, has no row of the months `asked`. `None`: they were counted and gave none,
    /// they are kept as they were, or the installation has no event of them. A run that finds nothing to write leaves only
    /// its job row, and the first rebuild gives the table its insert day also when no month had ended: neither the rows
    /// nor that day say it.
    pub(super) async fn uncounted(
        &self,
        (table, by): (&str, ByRun),
        asked: (u32, u32),
        state: &State,
    ) -> Result<Option<NoMonth>, ReadError> {
        let is_asked = |month: &u32| (asked.0..=asked.1).contains(month);
        let runs = async {
            let coordination = self.q.coordination.lock().await;
            Ok(coordination.month_runs(table).await?)
        };
        let runs = self.within(runs).await?;
        if runs.keys().chain(&state.kept_months).any(is_asked) {
            return Ok(None);
        }
        let months = (asked.0.max(COUNTED.0), asked.1.min(COUNTED.1));
        if self.has_events(by, months, state.done_ins).await? {
            let first = self.first_month(by, months, state.is_rebuilding).await?;
            let failed = self.within(self.q.failed()).await?;
            let of_these = failed::of(&failed, |name| name == table, Some(months));
            return Ok(match (first, of_these) {
                (Some(first), Some(_)) => {
                    let first = self.within(self.q.or_failed(first, &[table])).await?;
                    Some(NoMonth::Until(first))
                }
                (first, _) => first.map(NoMonth::Until),
            });
        }
        let is_never = self.has_events(by, asked, state.done_ins).await?;
        Ok(is_never.then_some(NoMonth::Never))
    }

    /// Whether the table that feeds `by` has a row of one of the months from `from` to `to`, up to the insert day `day`.
    async fn has_events(
        &self,
        by: ByRun,
        (from, to): (u32, u32),
        day: u16,
    ) -> Result<bool, ReadError> {
        let sql = format!(
            "SELECT toUInt8(1) FROM bigbrotr.{} WHERE {} BETWEEN {from} AND {to} AND ins <= {day} LIMIT 1",
            by.fed_by, by.fed_month
        );
        let row: Vec<u8> = self.rows("events of the months", &sql, &[]).await?;
        Ok(!row.is_empty())
    }

    /// When the first of the months `asked` is counted. `None`: no day is counted yet.
    async fn first_month(
        &self,
        by: ByRun,
        asked: (u32, u32),
        is_rebuilding: bool,
    ) -> Result<Option<FirstCount>, ReadError> {
        let days = [by.fed_by];
        let Ok(cut) = self.within(self.q.last_day(&days, self.rest)).await? else {
            return Ok(None);
        };
        let ended = (asked.0, asked.1.min(month_of(cut) - 1));
        let is_due = self.has_events(by, ended, cut).await?;
        let sql = "SELECT since FROM bigbrotr.config_log ORDER BY at DESC LIMIT 1";
        let since: Vec<u64> = self.rows("start of history", sql, &[]).await?;
        let next: Option<Vec<NextJob>> = self.q.of_maintain("next").await?;
        // a rebuild counts the months that ended with no job
        let is_counting = is_rebuilding && is_due;
        let mut next = next.into_iter().flatten().filter(|_| !is_counting);
        let first = FirstMonth {
            cut,
            asked,
            is_due,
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
    // 03:00 here, that can have one of the months asked for: that of this day when one that ended has rows; else that after
    // the first day of the next month, with no history or one that starts in this month, or of the month after a later
    // one; and that after this day when history can bring an older one. Once the time has passed they are being counted.
    // With no hour of the job it is half an hour after midnight. Source of truth: docs/spec/statistics.md#monthly (a month
    // runs at the first closed day after its end) and the calendar.
    #[test]
    fn a_month_is_counted_after_its_end() {
        // 2027-01-02 is closed; it is 2027-01-03, 01:00 UTC.
        const NOW: i64 = MIDNIGHT + DAY_MS + H;
        let of = FirstMonth {
            cut: 20_820,
            asked: COUNTED,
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

        // of the months that were asked for: January and later, December alone, and one that has not begun
        let asked = |asked, since| FirstMonth { asked, since, ..of }.count(NOW).at_ms;
        assert_eq!(asked((202_701, 202_712), 0), first_of_february);
        assert_eq!(asked((202_612, 202_612), january - 1), tomorrow);
        // the start of history is after the end of November
        assert_eq!(asked((202_611, 202_611), january - 1), first_of_february);
        // 2027-04-01 is day 20,909
        let first_of_april = Some(20_910 * DAY_MS + 3 * H);
        assert_eq!(asked((202_703, 202_703), 0), first_of_april);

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
