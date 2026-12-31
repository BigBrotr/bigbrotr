//! The words beside numbers that a job counts: the periods that they are of, and that the last count failed or that nobody
//! can say so.

use bigbrotr_core::clock;
use bigbrotr_core::doc::{self, FailedTable, Missing, MissingWord};
use bigbrotr_core::time::{Axis, Date, End, Time, created_day, parse};
use bigbrotr_query::missing;

use super::blocks::{Notice, Tone};
use super::fmt;
use super::head::Context;
use super::html::Html;
use super::state;

/// `8 December 2026`, from `2026-12-08`.
fn said(day: &str) -> String {
    Date::parse_day(day).map_or_else(|| day.to_owned(), |day| fmt::day_said(day.days()))
}

/// `November 2026`, from `2026-11`.
pub(super) fn month_said(month: &str) -> String {
    match fmt::first_of(month) {
        Some(day) => {
            let (year, month, _) = fmt::civil(day);
            fmt::month_said(year, month)
        }
        None => month.to_owned(),
    }
}

/// The last month whose every day is complete, with the last complete day `day`.
pub(super) fn last_month(day: &str) -> Option<String> {
    let Ok(Time::At(last)) = parse(day, Axis::CreatedAt, End::Last) else {
        return None;
    };
    let next = created_day(last.saturating_add(1));
    let (next, this) = (next.get(..7)?, day.get(..7)?);
    if next != this {
        return Some(this.to_owned());
    }
    let (year, month) = this.split_once('-')?;
    let (year, month): (u16, u8) = (year.parse().ok()?, month.parse().ok()?);
    Some(match month {
        1 => format!("{:04}-12", year.checked_sub(1)?),
        _ => format!("{year:04}-{:02}", month - 1),
    })
}

/// Whether a number is of few relays, by the `low_coverage` of its month. A month that is missing there is not whole:
/// history asked no relay for it, and its number is of what came by the way.
pub(super) fn is_low(low_coverage: Option<bool>) -> bool {
    low_coverage.unwrap_or(true)
}

/// Nobody can say whether the last count failed, with the one cause: maintain, which counts, does not run, or its word
/// is not there.
pub(super) fn in_doubt(context: &Context, missing: &Missing, complete_to: &str) -> Option<Html> {
    let word = state::word("failed.next_ms", missing)?;
    let is_off = word == MissingWord::NotMeasured;
    let start = is_off && context.reader.is_ops();
    let lead = match is_off {
        true => "Nothing is counted now",
        false => "It is not known now whether the last count of these numbers failed",
    };
    let line = format!(
        "{} The numbers here are right, and complete to {}.",
        fmt::sentence(doc::unknown_failure(word)),
        said(complete_to)
    );
    let start = start.then(|| missing::START_MAINTAIN.to_owned());
    let notice = Notice {
        lead: lead.to_owned(),
        lines: vec![fmt::said(&line)],
        ways: start.into_iter().collect(),
        ..Notice::default()
    };
    Some(notice.into())
}

/// The last run of a table failed: the numbers are those of the runs before it. The name of the table is for the one who
/// runs this installation.
pub(super) fn failure(context: &Context, of: &FailedTable, complete_to: &str) -> Html {
    let (lead, numbers) = match of.months.as_slice() {
        [] => (
            "The last count of these numbers failed".to_owned(),
            format!("The numbers here are complete to {}.", said(complete_to)),
        ),
        months => {
            let of = match months {
                [month] => month_said(month),
                months => fmt::counted(months.len(), "month"),
            };
            let lack = "lacks what this count was to add; those of the other months are right.";
            let numbers = match months {
                [_] => format!("A number of that month {lack}"),
                _ => format!("A number of these months {lack}"),
            };
            (format!("The last count of {of} failed"), numbers)
        }
    };
    let mut lines = vec![fmt::said(&format!(
        "The cause: {}. {}; {}.",
        of.reason,
        of.tried(),
        of.next_try(clock::now_ms())
    ))];
    lines.push(fmt::said(&numbers));
    lines.extend((context.reader.is_ops()).then(|| fmt::said(&format!("{}.", of.says()))));
    Notice {
        tone: Tone::Warning,
        lead,
        lines,
        ..Notice::default()
    }
    .into()
}

#[cfg(test)]
mod tests;
