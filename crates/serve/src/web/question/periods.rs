//! What is known of a period of a question (docs/spec/web.md#state-of-a-period): one rule for its charts, its tables and
//! its answer, so that nothing but a counted 0 reads as "none seen".

use std::collections::BTreeSet;

use bigbrotr_core::doc::{Complete, LEFT_OUT, MissingWord, MonthCoverage, Period, SummaryItem};
use bigbrotr_core::time::Date;

use super::own::{Own, month_of};
use crate::web::chart::{PartOf, Value};
use crate::web::fmt;
use crate::web::home::{last_month, month_before, month_said};

/// How much of a period its number is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Whole,
    /// Few of the relays gave it, or history asked none of them for it.
    Low,
    /// Its last count failed: the number has what the counts before it had.
    Failed,
    /// It has not ended.
    Running {
        /// So far few of the relays gave it.
        is_low: bool,
    },
}

impl State {
    pub(super) fn is_running(self) -> bool {
        matches!(self, State::Running { .. })
    }

    /// After the name of the period.
    pub(super) fn words(self) -> &'static str {
        match self {
            State::Whole => "",
            State::Low => " (low coverage)",
            State::Failed => " (its last count failed)",
            State::Running { is_low: false } => " so far",
            State::Running { is_low: true } => " so far (low coverage)",
        }
    }

    pub(super) fn drawn(self, value: f64) -> Value {
        match self {
            State::Whole => Value::Whole(value),
            State::Low => Value::Low(value),
            State::Failed => Value::Part(value, PartOf::Ended("its last count failed".to_owned())),
            State::Running { is_low: false } => Value::so_far(value),
            State::Running { is_low: true } => {
                Value::Part(value, PartOf::Running("so far, low coverage".to_owned()))
            }
        }
    }
}

/// A period with its number.
pub(super) struct Point {
    /// Its first day, days since 1970-01-01.
    pub start: i64,
    pub value: u64,
    pub state: State,
}

impl Point {
    pub(super) fn drawn(&self) -> (i64, Value) {
        (self.start, self.state.drawn(fmt::float(self.value)))
    }
}

/// The day up to which a table has the months that ended, when its last insert day is `as_of`: one that has a month after its
/// end alone (`is_after_end`) counts it when the first day after it is closed (docs/spec/statistics.md#monthly).
pub(super) fn ended_by(as_of: &str, is_after_end: bool) -> String {
    match Date::parse_day(as_of) {
        Some(day) if is_after_end => fmt::day(day.days() - 1),
        _ => as_of.to_owned(),
    }
}

/// What a document says of its periods.
#[derive(Clone, Copy)]
pub(super) struct Periods<'a> {
    pub period: Period,
    /// The last insert day of the numbers, `2026-12-09`.
    pub as_of: &'a str,
    /// The coverage of the months; `None` in a document that has another one, or none.
    pub coverage: Option<&'a [MonthCoverage]>,
    /// The months whose last count failed (`months_failed`).
    pub failed: &'a [String],
    /// The table has a month after its end alone.
    pub is_after_end: bool,
    pub skipped: &'a [u16],
    pub left_out: &'a [u16],
    /// The words of a period in which nothing was counted.
    pub none: &'static str,
}

impl Periods<'_> {
    /// The period that starts on `start` has ended, and its table has it.
    pub(super) fn is_closed(&self, start: &str) -> bool {
        let end = Date::parse_day(self.as_of).map_or(0, Date::days);
        match self.period {
            Period::Day => true,
            Period::Week => Date::parse_day(start).is_some_and(|day| day.days() + 6 <= end),
            Period::Month => {
                let last = last_month(&ended_by(self.as_of, self.is_after_end));
                start
                    .get(..7)
                    .zip(last.as_deref())
                    .is_some_and(|(month, last)| month <= last)
            }
        }
    }

    /// The last count of the month of `start` failed.
    fn has_failed(&self, start: &str) -> bool {
        let month = start.get(..7).unwrap_or(start);
        self.failed.iter().any(|failed| failed == month)
    }

    pub(super) fn state(&self, start: &str, is_low: bool) -> State {
        if self.has_failed(start) {
            return State::Failed;
        }
        match (self.is_closed(start), is_low) {
            (false, is_low) => State::Running { is_low },
            (true, true) => State::Low,
            (true, false) => State::Whole,
        }
    }

    /// The state of the period of `start` by the coverage of its month.
    pub(super) fn state_of(&self, start: &str) -> State {
        let of_month = |of| coverage_of(of, start).map(|of| of.low_coverage);
        let is_low = self.coverage.is_some_and(|of| is_low(of_month(of)));
        self.state(start, is_low)
    }

    /// The state of `month`, whatever the periods of the chart are.
    pub(super) fn state_of_month(&self, month: &str) -> State {
        let months = Periods {
            period: Period::Month,
            ..*self
        };
        months.state_of(month)
    }

    /// The point of the period that starts on `start`, `2026-11-01`.
    pub(super) fn point(&self, start: &str, value: u64) -> Option<Point> {
        Some(Point {
            start: Date::parse_day(start)?.days(),
            value,
            state: self.state_of(start),
        })
    }

    /// Why the period that starts on the day `start` has no number of `kind`.
    pub(super) fn none(&self, kind: Option<u16>, start: i64) -> &'static str {
        let is_in = |kinds: &[u16]| kind.is_some_and(|kind| kinds.contains(&kind));
        if is_in(self.left_out) {
            LEFT_OUT
        } else if is_in(self.skipped) {
            MissingWord::NotCollected.label()
        } else if self.has_failed(&fmt::day(start)) {
            MissingWord::Failed.label()
        } else if self.is_after_end && !self.is_closed(&fmt::day(start)) {
            MissingWord::NotYet.label()
        } else {
            self.none
        }
    }

    /// What stands in the place of an answer where no period of the request has a number of `kind`: that there is nothing,
    /// `lead`, or that the kind is not counted, and why, in one sentence. `span`: the first and the last day of its periods.
    pub(super) fn nothing(
        &self,
        lead: String,
        own: &Own,
        kind: Option<u16>,
        (from, to): (i64, i64),
    ) -> (String, String) {
        let cut = Date::parse_day(self.as_of).map_or(0, Date::days);
        // by month the periods start after the request does, when it starts inside a month
        let since = own.given("since").and_then(fmt::first_of).unwrap_or(from);
        let until = own.given("until").and_then(fmt::last_day);
        let last = until.map_or(cut, |until| until.min(cut));
        let why = match (kind, self.none(kind, from)) {
            (Some(kind), LEFT_OUT) => {
                return (
                    format!("Kind {kind} is not counted here"),
                    "This question leaves it out: “How it is counted” says why.".to_owned(),
                );
            }
            (Some(kind), why) if why == MissingWord::NotCollected.label() => {
                return (
                    format!("Kind {kind} is not collected by this installation"),
                    "It asks no relay for it.".to_owned(),
                );
            }
            _ if since > cut => format!("The numbers end on {}.", fmt::day_said(cut)),
            _ if from > last => {
                let (since, last) = (fmt::day_said(since), fmt::day_said(last));
                format!(
                    "No month begins from {since} to {last}, and a month is here with its first day."
                )
            }
            _ => {
                let to = to.min(cut);
                // the last month where the table does not have it yet
                let month = month_of(to);
                let uncounted = self.is_after_end && !self.is_closed(&month);
                let start = fmt::first_of(&month).filter(|_| uncounted);
                let to = start.map_or(to, |start| start - 1);
                let none = (from <= to).then(|| {
                    let (from, to) = (fmt::day_said(from), fmt::day_said(to));
                    format!("None has a date from {from} to {to}.")
                });
                let later =
                    uncounted.then(|| format!("{} is counted after its end.", month_said(&month)));
                [none, later]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        };
        (lead, why)
    }
}

/// The months that the last count of a table of a document did not make.
pub(super) fn months_failed(complete: &Complete) -> &[String] {
    let failed = complete.failed.as_ref();
    failed.map_or(&[], |failed| &failed.months)
}

/// Whether a number is of few relays, by the `low_coverage` of its month in a document that says one of its months. No
/// month is whole because it is missing there: history asked no relay for it, and its number is of what came by the way.
pub(in crate::web) fn is_low(low_coverage: Option<bool>) -> bool {
    low_coverage.unwrap_or(true)
}

/// `is_low` of a number of the headline log.
pub(in crate::web) fn is_low_number(item: &SummaryItem) -> bool {
    item.name.has_coverage() && is_low(item.coverage.map(|of| of.low_coverage))
}

/// The months of `list` that begin on the days `from` to `to`, as a chart draws a month that is not recorded. `starts`: the
/// months of the document that have a number, the oldest first; `cut`: the one of them that the next page has whole. Nothing is
/// known here of the months of the other pages: a document that goes on ends before `cut` or with its last month, and one after a
/// cursor begins with its first month, or with those of `list` right before it.
pub(super) fn not_recorded<'a>(
    own: &Own,
    list: &[String],
    (from, to): (i64, i64),
    (cut, goes_on): (Option<&'a str>, bool),
    mut starts: impl DoubleEndedIterator<Item = &'a str>,
) -> Vec<(i64, Value)> {
    let off: BTreeSet<i64> = list
        .iter()
        .filter_map(|month| fmt::first_of(month))
        .collect();
    let first = starts.next();
    let last = cut.or(starts.next_back()).or(first);
    let last = last.filter(|_| goes_on).and_then(fmt::first_of);
    let to = last.map_or(to, |day| day - 1);
    let first = first.filter(|_| own.address.has("cursor"));
    let from = first.and_then(fmt::first_of).map_or(from, |first| {
        let before = std::iter::successors(Some(first), |day| Some(month_before(*day, 1)));
        let right_before = before.take_while(|day| *day == first || off.contains(day));
        right_before.last().unwrap_or(first)
    });
    let days = off.into_iter().filter(|day| (from..=to).contains(day));
    let word = MissingWord::NotRecorded.label();
    days.map(|day| (day, Value::None(word))).collect()
}

/// How the month of `start` was read; `None`: history did not ask for it.
pub(super) fn coverage_of<'a>(
    coverage: &'a [MonthCoverage],
    start: &str,
) -> Option<&'a MonthCoverage> {
    let month = start.get(..7).unwrap_or(start);
    coverage.iter().find(|of| of.month == month)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a table that has a month after its end has it once the first day after the month is closed; until then the
    // month waits, also on the evening of its last day, and is never "none seen". A table of days has a month with its last
    // day. Source of truth: docs/spec/statistics.md#monthly, "when `relay_day` holds an insert day after the last day of M".
    #[test]
    fn a_month_waits_for_the_day_after_it() {
        let of = |as_of, is_after_end| Periods {
            period: Period::Month,
            as_of,
            coverage: None,
            failed: &[],
            is_after_end,
            skipped: &[],
            left_out: &[],
            none: "no key seen",
        };
        let november = fmt::first_of("2026-11").unwrap();
        let waits = "not counted yet";
        for (as_of, is_after_end, is_closed, none) in [
            ("2026-11-29", true, false, waits),
            ("2026-11-30", true, false, waits),
            ("2026-12-01", true, true, "no key seen"),
            ("2026-11-29", false, false, "no key seen"),
            ("2026-11-30", false, true, "no key seen"),
        ] {
            let periods = of(as_of, is_after_end);
            assert_eq!(periods.is_closed("2026-11"), is_closed, "{as_of}");
            assert_eq!(periods.none(Some(1), november), none, "{as_of}");
            let last = last_month(&ended_by(as_of, is_after_end));
            assert_eq!(last.as_deref() == Some("2026-11"), is_closed, "{as_of}");
        }
    }

    // Property: a month whose first count failed has no number because of that: it is not "none seen", also where its table
    // has a later day, and the months beside it keep their words. Source of truth: docs/spec/web.md#states, "Statistic that
    // failed".
    #[test]
    fn a_month_whose_count_failed_is_not_none_seen() {
        let failed = ["2026-10".to_owned()];
        let periods = Periods {
            period: Period::Month,
            as_of: "2026-12-09",
            coverage: None,
            failed: &failed,
            is_after_end: true,
            skipped: &[],
            left_out: &[],
            none: "no key seen",
        };
        for (month, word) in [
            ("2026-09", "no key seen"),
            ("2026-10", "failed, tried again"),
            ("2026-11", "no key seen"),
            ("2026-12", "not counted yet"),
        ] {
            let start = fmt::first_of(month).unwrap();
            assert_eq!(periods.none(Some(1), start), word, "{month}");
        }
    }
}
