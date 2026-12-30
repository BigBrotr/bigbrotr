//! What an answer says of a statistics table whose last run failed (docs/spec/statistics.md#failed): maintain writes the
//! list into its status row at each tick, and every surface reads it there.

use std::time::SystemTime;

use bigbrotr_core::doc::{DISCOVERY, FailedTable, FirstCount, Missing, MissingWord};
use bigbrotr_core::unix_ms;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::role_status::Role;

use crate::denominator::month_name;
use crate::first_count::COUNTING_S;
use crate::status::{FAILED, field};
use crate::{Query, Rest};

/// The name of the ranking among the failed tables.
const RANK: &str = "rank";

impl Query {
    /// The tables that failed and those that wait behind them, as maintain last said it. They are beside the numbers of an
    /// answer, which are in ClickHouse: with PostgreSQL gone, as while it restarts, or a maintain that did not say it yet,
    /// `None`, and the answer has the word of `not_read` for them.
    pub(crate) async fn failed(&self, rest: Rest) -> Option<Vec<FailedTable>> {
        let roles = rest.extra(async |_| {
            let roles = self.coordination.lock().await.role_statuses().await;
            roles.map_err(LookupError::Store)
        });
        let roles = roles.await.ok()?.ok()?;
        match roles.iter().find(|r| r.role == Role::Maintain) {
            Some(maintain) => field(maintain, FAILED),
            // no maintain ever ran, so no run of it failed
            None => Some(Vec::new()),
        }
    }

    /// The run of the ranking that failed, or that waits for a table that did, by the rule of `failed`.
    pub(crate) async fn failed_rank(&self, rest: Rest) -> Option<Option<Box<FailedTable>>> {
        let failed = self.failed(rest).await?.into_iter();
        Some(failed.filter(|of| of.table == RANK).map(Box::new).next())
    }

    /// `first` of a count that waits for one of `tables`, with the failure of it; no table: for any one. `asked`: as in
    /// `of`.
    pub(crate) async fn or_failed(
        &self,
        first: FirstCount,
        tables: &[&str],
        asked: Option<(u32, u32)>,
        rest: Rest,
    ) -> FirstCount {
        let Some(failed) = self.failed(rest).await else {
            let missing = Missing(not_read::<()>(None).into_iter().collect());
            return FirstCount { missing, ..first };
        };
        // a run of the ranking and a pass of the discovery hold back no count
        let is_read = |table: &str| match tables {
            [] => ![RANK, DISCOVERY].contains(&table),
            tables => tables.contains(&table),
        };
        match of(&failed, is_read, asked) {
            Some(failed) => with(first, failed.clone(), unix_ms(SystemTime::now())),
            None => first,
        }
    }
}

/// The word in `missing` for the `failed` of an answer: with none it would say that every table is made.
pub(crate) fn not_read<T>(failed: Option<&T>) -> Option<(String, MissingWord)> {
    let word = || ("failed".to_owned(), MissingWord::NotRead);
    failed.is_none().then(word)
}

/// The first of `failed` that is one of the tables of an answer: one that failed itself before one that waits. `asked`:
/// the first and the last month of the answer, YYYYMM: a month outside of them is not missing in it.
pub(crate) fn of(
    failed: &[FailedTable],
    is_read: impl Fn(&str) -> bool,
    asked: Option<(u32, u32)>,
) -> Option<&FailedTable> {
    let lacks = |failed: &&FailedTable| {
        asked.is_none_or(|(from, to)| {
            // the names of the months have the order of the time, and those before 2020 are one
            let is_asked = |month: &String| match month.as_str() {
                "before 2020" => from < 202_001,
                "from 2040" => to > 203_912,
                month => (month_name(from).as_str()..=month_name(to).as_str()).contains(&month),
            };
            failed.months.is_empty() || failed.months.iter().any(is_asked)
        })
    };
    let read = failed.iter().filter(|failed| is_read(&failed.table));
    read.filter(lacks)
        .min_by_key(|failed| failed.waits_for.is_some())
}

/// The seconds to the next try of `failed`, and those of a count that goes on when it is due or runs.
pub(crate) fn wait_s(failed: &FailedTable, now_ms: i64) -> u32 {
    let at_ms = failed.next(now_ms);
    let wait = at_ms.and_then(|at| u32::try_from(at.saturating_sub(now_ms) / 1000).ok());
    wait.map_or(COUNTING_S, |wait| wait.max(1))
}

/// `first` when a count that it waits for failed: the next try can be the one that ends well.
fn with(first: FirstCount, failed: FailedTable, now_ms: i64) -> FirstCount {
    FirstCount {
        at_ms: failed.next(now_ms),
        in_s: wait_s(&failed, now_ms),
        failed: Some(Box::new(failed)),
        ..first
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::doc::{FailedWhy, Period};

    use super::*;
    use crate::first_count::wait;

    const NOW: i64 = 1_798_520_000_000;

    fn failed(table: &str, waits_for: Option<&str>, months: &[&str]) -> FailedTable {
        FailedTable {
            table: table.to_owned(),
            waits_for: waits_for.map(str::to_owned),
            why: FailedWhy::Time,
            reason: "it took longer than it may".to_owned(),
            months: months.iter().map(|month| (*month).to_owned()).collect(),
            since_ms: NOW,
            tries: 1,
            tried_ms: NOW,
            next_ms: Some(NOW + 600_000),
        }
    }

    // Property: a wait for a table that failed ends at its next try, with a second at least, and when the try is due or
    // runs the reader asks again after the time of a count that goes on. Source of truth: docs/spec/api.md#first-count.
    #[test]
    fn the_wait_is_that_of_the_next_try() {
        let first = wait(Period::Month, NOW - 1, NOW);
        assert_eq!(first.when(), "the months that ended are being counted now");
        let of = |now| with(first.clone(), failed("overlap", None, &[]), now);
        let soon = of(NOW);
        assert_eq!((soon.at_ms, soon.in_s), (Some(NOW + 600_000), 600));
        assert!(
            soon.when()
                .starts_with("overlap failed: it took longer than it may; ")
        );
        assert!(soon.when().ends_with(" UTC, in 10 min"), "{}", soon.when());
        assert_eq!(of(NOW + 599_900).in_s, 1);
        let due = of(NOW + 600_000);
        assert_eq!((due.at_ms, due.in_s), (None, COUNTING_S));
        assert!(
            due.when().ends_with("the next try is due now, or runs"),
            "{}",
            due.when()
        );
    }

    // Property: an answer names the failed table that it reads, before one that only waits, and not for a month that it
    // does not have. Source of truth: docs/spec/api.md#res-stats.
    #[test]
    fn an_answer_names_its_own_failure() {
        let all = [
            failed("replication_month", Some("overlap"), &["2026-11"]),
            failed("overlap", None, &["before 2020", "2026-11"]),
            failed("zap_month", None, &[]),
        ];
        let named = |tables: &[&str], asked| {
            of(&all, |table| tables.contains(&table), asked).map(|failed| failed.table.as_str())
        };
        assert_eq!(
            named(&["replication_month", "overlap"], None),
            Some("overlap")
        );
        assert_eq!(
            named(&["replication_month"], None),
            Some("replication_month")
        );
        assert_eq!(named(&["kind_day"], None), None);
        assert_eq!(
            named(&["overlap"], Some((202_611, 202_612))),
            Some("overlap")
        );
        assert_eq!(named(&["overlap"], Some((202_612, 202_612))), None);
        assert_eq!(named(&["overlap"], Some((202_001, 202_003))), None);
        assert_eq!(
            named(&["overlap"], Some((197_001, 202_003))),
            Some("overlap")
        );
        assert_eq!(
            named(&["zap_month"], Some((202_612, 202_612))),
            Some("zap_month")
        );
    }
}
