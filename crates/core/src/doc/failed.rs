//! A statistics table that a run could not make, and the other jobs that say a failure in the same way
//! (docs/spec/statistics.md#failed). The job writes the failure, and the terminal, the documents and the pages take its
//! words from here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::MissingWord;
use super::status::every_key_required;
use crate::time::{age, at_second};

/// The name among the failed tables of the discovery of relays: what of the events it could not read
/// (docs/spec/census.md#read-left).
pub const DISCOVERY: &str = "discovery";

/// The months of a failure that its words name; the others are a number.
const NAMED: usize = 2;

/// Why a run failed. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailedWhy {
    /// The engine refused a statement its memory.
    Memory,
    /// The disk has no room for it.
    Space,
    /// A statement took longer than it may.
    Time,
    /// Another error: `reason` names it.
    Other,
}

impl FailedWhy {
    /// Its reason in plain words; `None` where the error itself names it.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            FailedWhy::Memory => Some("there was not enough memory for it"),
            FailedWhy::Space => Some("the disk has no room for it"),
            FailedWhy::Time => Some("it took longer than it may"),
            FailedWhy::Other => None,
        }
    }
}

/// A statistics table whose last run failed, or that waits behind such a table; the ranking and the discovery of relays
/// say a failure here too. It leaves when the table is made again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct FailedTable {
    /// The name of the table; `rank` for a run of the ranking, `discovery` for a pass that finds relays in the events.
    pub table: String,
    /// Null for a table that failed itself; else the table that it waits for, which failed: `why`, `reason` and the next
    /// try are those of that one.
    pub waits_for: Option<String>,
    pub why: FailedWhy,
    /// The same in plain words. It holds no path, no number of the host and no byte of an event.
    pub reason: String,
    /// The months that were not made, `YYYY-MM`, or `before 2020`; empty for a table that is not made month by month.
    pub months: Vec<String>,
    /// The first failure since the table was made last.
    pub since_ms: i64,
    /// The tries that failed since then.
    pub tries: u32,
    /// The last of them.
    pub tried_ms: i64,
    /// When it is tried again; null while the job that makes it runs.
    pub next_ms: Option<i64>,
}

/// The next try with no time: it runs, or comes as soon as maintain runs.
const DUE: &str = "the next try is due";

/// Why nobody can say now whether a count failed, by the word of `failed` in `missing`: the state of the jobs is what
/// maintain last said, in PostgreSQL. A role that does not run is named, and no engine that answers.
pub fn unknown_failure(word: MissingWord) -> &'static str {
    match word {
        MissingWord::NotMeasured => "maintain does not run",
        MissingWord::NotYet => "maintain has not read the state of its jobs yet",
        _ => "PostgreSQL does not answer",
    }
}

impl FailedTable {
    /// `overlap failed for 2019-12: there was not enough memory for it`; `replication_month waits for overlap, which
    /// failed: there was not enough memory for it`.
    pub fn says(&self) -> String {
        let (table, reason) = (&self.table, &self.reason);
        match &self.waits_for {
            Some(of) => format!("{table} waits for {of}, which failed: {reason}"),
            None => format!("{table} failed{}: {reason}", self.of_months()),
        }
    }

    /// ` for 2019-12`, ` for 2019-12, 2020-01 and 3 more months`.
    fn of_months(&self) -> String {
        let Some((first, rest)) = self.months.split_first() else {
            return String::new();
        };
        let (named, more) = rest.split_at(rest.len().min(NAMED - 1));
        let named: Vec<&str> = [first]
            .into_iter()
            .chain(named)
            .map(String::as_str)
            .collect();
        let more = match more.len() {
            0 => String::new(),
            1 => " and 1 more month".to_owned(),
            n => format!(" and {n} more months"),
        };
        format!(" for {}{more}", named.join(", "))
    }

    /// `1 try since 2026-12-29 02:54 UTC`.
    pub fn tried(&self) -> String {
        let tries = match self.tries {
            1 => "1 try".to_owned(),
            n => format!("{n} tries"),
        };
        format!("{tries} since {}", at_minute(self.since_ms))
    }

    /// The next try after `now_ms`; `None` while it runs or is due.
    pub fn next(&self, now_ms: i64) -> Option<i64> {
        self.next_ms.filter(|next| *next > now_ms)
    }

    /// `the next try is at 2026-12-29 06:12 UTC, in 17 min`.
    pub fn next_try(&self, now_ms: i64) -> String {
        match self.next(now_ms) {
            Some(next) => {
                let wait = u64::try_from(next.saturating_sub(now_ms)).unwrap_or(0);
                format!("the next try is at {}, in {}", at_minute(next), age(wait))
            }
            None => DUE.to_owned(),
        }
    }

    /// `the next try is at 2026-12-29 06:12 UTC`, for a text with no time of its own.
    pub fn next_at(&self) -> String {
        match self.next_ms {
            Some(next) => format!("the next try is at {}", at_minute(next)),
            None => DUE.to_owned(),
        }
    }

    /// The clause that every surface says: what failed, why, since when, and when it is tried again.
    pub fn clause(&self, now_ms: i64) -> String {
        format!(
            "{}; {}; {}",
            self.says(),
            self.tried(),
            self.next_try(now_ms)
        )
    }
}

/// Those of `failed` that failed themselves in one name, with the first of them: `overlap`, `overlap and 2 more`.
/// `None` with no failure.
pub fn failed_first(failed: &[FailedTable]) -> Option<(String, &FailedTable)> {
    let mut own = failed.iter().filter(|failed| failed.waits_for.is_none());
    let first = own.next()?;
    let named = match own.count() {
        0 => first.table.clone(),
        n => format!("{} and {n} more", first.table),
    };
    Some((named, first))
}

/// `2026-12-29 02:54 UTC`.
fn at_minute(ms: i64) -> String {
    let mut at = at_second(ms.div_euclid(60_000) * 60_000);
    at.replace_range(at.len() - ":00 UTC".len().., " UTC");
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-29 02:54:19 UTC (`date -u -d '2026-12-29 02:54:19' +%s`).
    const SINCE: i64 = 1_798_512_859_000;

    fn failed(waits_for: Option<&str>, months: &[&str]) -> FailedTable {
        FailedTable {
            table: "overlap".to_owned(),
            waits_for: waits_for.map(str::to_owned),
            why: FailedWhy::Memory,
            reason: "there was not enough memory for it".to_owned(),
            months: months.iter().map(|month| (*month).to_owned()).collect(),
            since_ms: SINCE,
            tries: 1,
            tried_ms: SINCE,
            next_ms: Some(SINCE + 3_600_000),
        }
    }

    // Property: the clause names the table, at most two of its months, the reason, since when and the next try, which is
    // due once its time has passed or is not known; a table behind another one says that it waits for it. Source of truth:
    // docs/spec/statistics.md#failed, the times by `date -u`.
    #[test]
    fn the_clause_of_a_failure() {
        assert_eq!(
            failed(None, &["2019-12"]).clause(SINCE + 43 * 60_000),
            "overlap failed for 2019-12: there was not enough memory for it; 1 try since 2026-12-29 02:54 UTC; \
             the next try is at 2026-12-29 03:54 UTC, in 17 min"
        );
        let two = FailedTable {
            tries: 2,
            next_ms: None,
            ..failed(Some("relay_day"), &["2019-12"])
        };
        assert_eq!(
            two.clause(SINCE),
            "overlap waits for relay_day, which failed: there was not enough memory for it; 2 tries since 2026-12-29 \
             02:54 UTC; the next try is due"
        );
        assert_eq!(failed(None, &[]).next(SINCE + 3_600_000), None);
        let all = [failed(None, &[]), failed(Some("x"), &[]), failed(None, &[])];
        let named = |failed: &[FailedTable]| failed_first(failed).map(|(named, _)| named);
        assert_eq!(named(&all[..2]).as_deref(), Some("overlap"));
        assert_eq!(named(&all).as_deref(), Some("overlap and 1 more"));
        assert_eq!(named(&all[1..2]), None);
        let months = |months| failed(None, months).of_months();
        assert_eq!(months(&[]), "");
        assert_eq!(months(&["a", "b"]), " for a, b");
        assert_eq!(months(&["a", "b", "c"]), " for a, b and 1 more month");
        assert_eq!(months(&["a", "b", "c", "d"]), " for a, b and 2 more months");
    }
}
