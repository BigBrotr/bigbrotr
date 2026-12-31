//! What an answer says of a statistics table whose last run failed (docs/spec/statistics.md#failed): maintain writes the
//! list into its status row at each tick, and every surface reads it there.

use std::time::SystemTime;

use bigbrotr_core::doc::{DISCOVERY, FailedTable, FirstCount, Missing, MissingWord};
use bigbrotr_core::unix_ms;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus};

use crate::denominator::month_name;
use crate::first_count::COUNTING_S;
use crate::status::{FAILED, field, runs};
use crate::{Query, Rest};

/// The name of the ranking among the failed tables.
const RANK: &str = "rank";

/// What is known of the runs that failed. It is beside the numbers of an answer, which are in ClickHouse.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct Failures {
    /// The tables that failed and those that wait behind them, as maintain last said it: only maintain makes them again.
    tables: Vec<FailedTable>,
    /// Why nobody can say now whether another one failed.
    unknown: Option<MissingWord>,
}

impl Failures {
    fn of(maintain: Option<&RoleStatus>, now_ms: i64) -> Failures {
        // no maintain ever ran, so no run of it failed
        let Some(maintain) = maintain else {
            return Failures::default();
        };
        let mut tables: Option<Vec<FailedTable>> = field(maintain, FAILED);
        let unknown = match &tables {
            _ if !runs(maintain, now_ms) => Some(MissingWord::NotMeasured),
            None => Some(MissingWord::NotYet),
            Some(_) => None,
        };
        // the time that it said is that of a try which nobody makes now
        if unknown.is_some() {
            tables
                .iter_mut()
                .flatten()
                .for_each(|failed| failed.next_ms = None);
        }
        Failures {
            tables: tables.unwrap_or_default(),
            unknown,
        }
    }

    /// The first of them that is one of the tables of an answer, one that failed itself before one that waits, else the
    /// word of `failed` in its `missing`: with none it would say that every table is made. A failure that maintain said
    /// before it stopped has the word for its next try. `asked`: the first and the last month of the answer, YYYYMM: a month
    /// outside of them is not missing in it.
    pub(crate) fn among(
        &self,
        is_read: impl Fn(&str) -> bool,
        asked: Option<(u32, u32)>,
    ) -> (Option<FailedTable>, Option<(String, MissingWord)>) {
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
        let read = self.tables.iter().filter(|failed| is_read(&failed.table));
        let failed = read
            .filter(lacks)
            .min_by_key(|failed| failed.waits_for.is_some());
        let of = match failed {
            Some(_) => "failed.next_ms",
            None => "failed",
        };
        (
            failed.cloned(),
            self.unknown.map(|word| (of.to_owned(), word)),
        )
    }

    /// The run of the ranking, by the rule of `among`.
    pub(crate) fn rank(&self) -> (Option<Box<FailedTable>>, Option<(String, MissingWord)>) {
        let (failed, unknown) = self.among(|table| table == RANK, None);
        (failed.map(Box::new), unknown)
    }
}

impl Query {
    /// The state of the runs, and the one place that decides why it is not known: PostgreSQL, which holds it, does not
    /// answer, as while it restarts, or maintain, which writes it, does not run or has not read it.
    pub(crate) async fn failed(&self, rest: Rest) -> Failures {
        let roles = rest.extra(async |_| {
            let roles = self.coordination.lock().await.role_statuses().await;
            roles.map_err(LookupError::Store)
        });
        match roles.await {
            Ok(Ok(roles)) => {
                let maintain = roles.iter().find(|r| r.role == Role::Maintain);
                Failures::of(maintain, unix_ms(SystemTime::now()))
            }
            _ => Failures {
                unknown: Some(MissingWord::NotRead),
                ..Failures::default()
            },
        }
    }

    /// `first` of a count that waits for one of `tables`, with the failure of it; no table: for any one. `asked`: as in
    /// `Failures::among`.
    pub(crate) async fn or_failed(
        &self,
        first: FirstCount,
        tables: &[&str],
        asked: Option<(u32, u32)>,
        rest: Rest,
    ) -> FirstCount {
        // a run of the ranking and a pass of the discovery hold back no count
        let is_read = |table: &str| match tables {
            [] => ![RANK, DISCOVERY].contains(&table),
            tables => tables.contains(&table),
        };
        let (failed, unknown) = self.failed(rest).await.among(is_read, asked);
        let first = FirstCount {
            missing: Missing(unknown.into_iter().collect()),
            ..first
        };
        match failed {
            Some(failed) => with(first, failed, unix_ms(SystemTime::now())),
            None => first,
        }
    }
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
    use bigbrotr_store::pg::rows::role_status::State;
    use serde_json::json;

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
            due.when().ends_with("the next try is due"),
            "{}",
            due.when()
        );
    }

    // Property: an answer names the failed table that it reads, before one that only waits, and not for a month that it
    // does not have. Source of truth: docs/spec/api.md#res-stats.
    #[test]
    fn an_answer_names_its_own_failure() {
        let tables = vec![
            failed("replication_month", Some("overlap"), &["2026-11"]),
            failed("overlap", None, &["before 2020", "2026-11"]),
            failed("zap_month", None, &[]),
        ];
        let unknown = Some(MissingWord::NotMeasured);
        let all = Failures { tables, unknown };
        let named = |tables: &[&str], asked| {
            let (failed, word) = all.among(|table| tables.contains(&table), asked);
            // the word is that of the field which is null
            let of = if failed.is_some() {
                "failed.next_ms"
            } else {
                "failed"
            };
            assert_eq!(word, unknown.map(|word| (of.to_owned(), word)));
            failed.map(|failed| failed.table)
        };
        let some = |table: &str| Some(table.to_owned());
        assert_eq!(
            named(&["replication_month", "overlap"], None),
            some("overlap")
        );
        assert_eq!(
            named(&["replication_month"], None),
            some("replication_month")
        );
        assert_eq!(named(&["kind_day"], None), None);
        assert_eq!(
            named(&["overlap"], Some((202_611, 202_612))),
            some("overlap")
        );
        assert_eq!(named(&["overlap"], Some((202_612, 202_612))), None);
        assert_eq!(named(&["overlap"], Some((202_001, 202_003))), None);
        assert_eq!(
            named(&["overlap"], Some((197_001, 202_003))),
            some("overlap")
        );
        assert_eq!(
            named(&["zap_month"], Some((202_612, 202_612))),
            some("zap_month")
        );
    }
    // Property: a maintain that does not run is named, whether it was stopped or its last tick is too old for a process that
    // only is slow, and one that runs and has said nothing is another cause; one that runs and says that none failed leaves
    // nothing unknown. Source of truth: docs/spec/statistics.md#failed, and 10 min for a process that hangs
    // (docs/spec/flow.md#alerts, `RoleDown`).
    #[test]
    fn a_role_that_does_not_run_is_named() {
        let of = |state, age_ms: u64, fields: serde_json::Value| {
            let at = SystemTime::UNIX_EPOCH
                + std::time::Duration::from_millis(u64::try_from(NOW).unwrap() - age_ms);
            let row = RoleStatus {
                role: Role::Maintain,
                at,
                state,
                since: at,
                fields: fields.as_object().unwrap().clone(),
            };
            Failures::of(Some(&row), NOW).unknown
        };
        let (none, unsaid) = (json!({ "failed": [] }), json!({}));
        assert_eq!(of(State::Running, 600_000, none.clone()), None);
        assert_eq!(
            of(State::Running, 600_000, unsaid.clone()),
            Some(MissingWord::NotYet)
        );
        for fields in [none, unsaid] {
            let stopped = of(State::Stopped, 0, fields.clone());
            let gone = of(State::Running, 600_001, fields);
            assert_eq!([stopped, gone], [Some(MissingWord::NotMeasured); 2]);
        }
        assert_eq!(Failures::of(None, NOW).unknown, None);

        // a table that failed before maintain stopped has no time of a next try
        let row = |state| RoleStatus {
            role: Role::Maintain,
            at: SystemTime::UNIX_EPOCH
                + std::time::Duration::from_millis(u64::try_from(NOW).unwrap()),
            state,
            since: SystemTime::UNIX_EPOCH,
            fields: json!({ "failed": [failed("overlap", None, &[])] })
                .as_object()
                .unwrap()
                .clone(),
        };
        let next = |state| {
            let (failed, word) = Failures::of(Some(&row(state)), NOW).among(|_| true, None);
            (failed.unwrap().next_ms, word)
        };
        assert_eq!(next(State::Running), (Some(NOW + 600_000), None));
        let word = ("failed.next_ms".to_owned(), MissingWord::NotMeasured);
        assert_eq!(next(State::Stopped), (None, Some(word)));
    }
}
