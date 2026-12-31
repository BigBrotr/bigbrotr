//! The request of a question page: its parameters as the reader gave them, the links that change them, and the periods
//! that they ask for (docs/spec/web.md#stats-page).

use bigbrotr_core::doc::{AnswerRange, Compare, Period};
use bigbrotr_core::time::Date;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{Paging, Range, Since, When};

use super::one_month::ByMonth;
use super::over_time::Earlier;
use crate::http::params;
use crate::web::address::Address;
use crate::web::blocks::{Choice, Field};
use crate::web::fmt;
use crate::web::home::{last_month, month_before};

/// The parameters that no link to another period keeps.
const TIMES: [&str; 4] = ["since", "until", "month", "cursor"];
/// The start of a request for every period.
const EVERY: &str = "all";

/// The condition of a statement on the one relay that the reader asked for, where he did: by its name in the rows
/// `found`, because he can give another of its addresses.
pub(super) fn relay_is(asked: Option<&RelayUrl>, found: Option<&str>) -> Option<String> {
    let name = found
        .or(asked.map(RelayUrl::as_str))
        .filter(|_| asked.is_some())?;
    Some(format!("relay = {}", fmt::sql_text(name)))
}

#[derive(Clone)]
pub(in crate::web) struct Own {
    pub path: &'static str,
    pub address: Address,
    /// Days since 1970-01-01.
    pub today: i64,
    pub page: params::Page,
}

impl Own {
    /// The value of `name` as the reader gave it.
    pub(super) fn given(&self, name: &str) -> Option<&str> {
        let given = self.address.0.iter().find(|(n, _)| n == name);
        given.map(|(_, value)| &**value)
    }

    /// This page with other parameters.
    pub(super) fn to(&self, without: &[&str], with: &[(&str, &str)]) -> String {
        self.address.to(self.path, without, with)
    }

    /// The document of this page with these parameters in place of its own.
    pub(super) fn document(&self, without: &[&str], with: &[(&str, &str)]) -> String {
        let without: Vec<&str> = without.iter().copied().chain(["tables"]).collect();
        let path = format!("/v1{}", self.path);
        self.address.to(&path, &without, with)
    }

    /// `document` of a page that has no room for the periods of `earlier`: it begins after them.
    pub(super) fn document_after(
        &self,
        earlier: Option<&Earlier>,
        without: &[&str],
        with: &[(&str, &str)],
    ) -> String {
        let since = earlier.and_then(|earlier| earlier.from.as_deref());
        let since = since.map(|from| ("since", from));
        let with: Vec<(&str, &str)> = with.iter().copied().chain(since).collect();
        self.document(without, &with)
    }

    /// The document of the one month `month`.
    pub(super) fn of_month(&self, month: &str, with: &[(&str, &str)]) -> String {
        let with: Vec<(&str, &str)> = [("month", month)]
            .into_iter()
            .chain(with.iter().copied())
            .collect();
        self.document(&["since", "until", "limit", "cursor"], &with)
    }

    /// The page of the document, with `limit` rows where the reader asks for no other number.
    pub(super) fn paging(&self, limit: u16) -> Paging<'_> {
        Paging {
            limit: self.limit(limit),
            after: self.page.after(),
        }
    }

    /// The page of a document that opens with `rows` and has room for `most`.
    pub(super) fn opening(&self, rows: u16, most: u16) -> Paging<'_> {
        self.paging(if self.address.has("limit") {
            most
        } else {
            rows
        })
    }

    /// The rows that the reader asks for, of the `most` that the page has room for (docs/spec/web.md#speed).
    pub(super) fn limit(&self, most: u16) -> u16 {
        if self.address.has("limit") {
            self.page.limit.min(most)
        } else {
            most
        }
    }

    /// The parameter `name` as a field of the form.
    pub(super) fn field(
        &self,
        name: &'static str,
        label: &'static str,
        hint: &'static str,
    ) -> Field {
        Field {
            id: format!("f-{name}"),
            name: name.to_owned(),
            label,
            value: self.address.values(name).collect::<Vec<_>>().join(", "),
            hint,
            is_wide: false,
            note: None,
        }
    }

    /// The fields of the time of a question.
    pub(super) fn time_fields(&self, is_kept: bool) -> Vec<Field> {
        let mut fields = vec![
            self.field("since", "From", "2026-01, 2026-11-28, all"),
            self.field("until", "To", "2026-12, 2026-12-08"),
            self.field("month", "Only the month", "2026-11"),
        ];
        // a table that keeps only its last state has no earlier one
        fields.extend(is_kept.then(|| self.field("as_of", "As counted on", "2026-12-08")));
        fields
    }

    /// The day on which the numbers end at the latest: that of `as_of`, or yesterday.
    pub(super) fn newest(&self) -> i64 {
        let as_of = self.given("as_of").and_then(Date::parse_day);
        as_of.map_or(self.today - 1, Date::days)
    }

    /// Over the chart: so many months, the one that still runs with them: the same start by day and by month.
    pub(super) fn spans(&self, period: Period) -> Vec<Choice> {
        let back = |months: i64| month_of(month_before(self.newest(), months - 1));
        let year = ("12 months", back(12));
        // `unnamed`: what a request with no start has
        let (spans, unnamed) = match period {
            Period::Day => {
                let days = ("30 days", fmt::day(self.newest() - 29));
                ([days, ("3 months", back(3)), year], "30 days")
            }
            Period::Week | Period::Month => {
                let every = ("all", EVERY.to_owned());
                ([("3 months", back(3)), year, every], "12 months")
            }
        };
        let since = self.given("since");
        let has_end = self.address.has("until") || self.address.has("month");
        let spans = spans.map(|(text, start)| {
            let is_unnamed = text == unnamed;
            let given = if is_unnamed { "" } else { &*start };
            Choice {
                text: text.to_owned(),
                href: self.to(&TIMES, &[("since", given)]),
                is_here: !has_end && since.map_or(is_unnamed, |since| since == start),
            }
        });
        spans.into()
    }

    /// The same question by another period.
    pub(super) fn by(&self, words: &[(&str, Period)], here: Period, start: Period) -> Vec<Choice> {
        // the days of the whole record are more than a chart can show
        let has_every = self.given("since") == Some(EVERY);
        let of = |(text, period): &(&str, Period)| {
            let is_long = has_every && *period == Period::Day;
            let without: &[&str] = if is_long { &TIMES } else { &["cursor"] };
            let value = if *period == start { "" } else { word(*period) };
            Choice {
                text: (*text).to_owned(),
                href: self.to(without, &[("period", value)]),
                is_here: here == *period,
            }
        };
        words.iter().map(of).collect()
    }

    /// The first and the last day of the periods of a document, whose ends are `range`: a week or a month is in it with its
    /// first day, and then whole.
    pub(super) fn span(&self, range: &AnswerRange, period: Period) -> (i64, i64) {
        let from = range.since.as_deref().and_then(fmt::first_of);
        // the numbers begin with 1970
        let from = from.unwrap_or_default();
        let to = fmt::last_day(&range.until).unwrap_or_default();
        match period {
            Period::Day => (from, to),
            Period::Week => {
                let first = week_of(from);
                let from = if first == from { from } else { first + 7 };
                (from, week_of(to) + 6)
            }
            Period::Month => {
                let month = month_before(from, 0);
                let from = if month == from {
                    from
                } else {
                    month_before(from, -1)
                };
                (from, month_before(to, -1) - 1)
            }
        }
    }

    /// The last month, `2026-11`, that is closed at the end of the insert day `as_of` and ends in the request; `None` for a
    /// request that begins after it, and for a month before 1970, of which no statistics are.
    pub(super) fn last_month(&self, as_of: &str) -> Option<(String, Range)> {
        let closed = last_month(as_of)?;
        let named = self.given("month").or(self.given("until"));
        let named = named.and_then(last_month);
        let month = named.map_or(closed.clone(), |named| named.min(closed));
        let from = self.given("month").or(self.given("since"));
        if from.and_then(fmt::first_of) > fmt::last_day(&month) {
            return None;
        }
        of_one(&month)
    }

    /// The newest `most` periods of a request that begins before them: the first day of the first one, and `range` from it
    /// on. `counted_to`: the last insert day of the statistics, which can be days ago.
    pub(super) fn newest_periods(
        &self,
        range: Range,
        (period, most): (Period, usize),
        counted_to: Option<u16>,
    ) -> Option<(i64, Range)> {
        let newest = counted_to.map_or(self.newest(), |day| self.newest().min(day.into()));
        let since = self.given("since")?;
        // `all` is no day
        let since = fmt::first_of(since).unwrap_or(i64::MIN);
        let until = self.given("until").and_then(fmt::last_day);
        let end = until.map_or(newest, |until| until.min(newest));
        let before = i64::try_from(most).ok()? - 1;
        let first = match period {
            Period::Day => end - before,
            Period::Week => week_of(end) - 7 * before,
            Period::Month => month_before(end, before),
        };
        let range = Range {
            since: Since::At(When::parse(&start_of(period, first)).ok()?),
            ..range
        };
        (since < first).then_some((first, range))
    }

    /// The month of the answer (docs/spec/web.md#stats-page, part 2): the last closed one of the request, and while that has
    /// no number the last one that has one. `whole`: where the document of the `chart` ends before the request, that of
    /// `whole_of`. `counted`: the months of a document that have a number, the oldest first.
    pub(super) fn month_of_answer<D: ByMonth>(
        &self,
        as_of: &str,
        (chart, whole): (&D, Option<&D>),
        counted: impl Fn(&D) -> Vec<String>,
    ) -> Option<(String, Range)> {
        let closed = self.last_month(as_of);
        let docs = [Some(chart), whole].into_iter().flatten();
        let mut counted: Vec<String> = docs.flat_map(counted).collect();
        if let Some((month, _)) = &closed
            && counted.contains(month)
        {
            return closed;
        }
        // with none at all the parts of the page are still those of the closed month
        let has_later = whole.unwrap_or(chart).goes_on() && closed.is_some();
        let newest = counted.pop().filter(|_| !has_later);
        newest.and_then(|month| of_one(&month)).or(closed)
    }

    /// A document with a next page can end between two items of one period, which is then on the page after it: that period
    /// of `starts`, and the way to the page. A document of one period alone is cut nowhere, and its cursor `next` leads on.
    pub(super) fn cut<'a>(
        &self,
        next: Option<&str>,
        mut starts: impl DoubleEndedIterator<Item = &'a str>,
    ) -> (Option<&'a str>, Option<String>) {
        let Some(next) = next else {
            return (None, None);
        };
        let first = starts.next();
        match starts.next_back() {
            Some(last) if Some(last) != first => {
                let href = self.to(&["cursor", "month"], &[("since", last)]);
                (Some(last), Some(href))
            }
            _ => (None, Some(self.to(&[], &[("cursor", next)]))),
        }
    }

    /// Against which period each number stands: two more columns of the numbers.
    pub(super) fn compared(&self) -> Vec<Choice> {
        let here = self.given("compare").unwrap_or_default();
        let of = [
            ("alone", ""),
            ("against the period before", Compare::Previous.as_str()),
            ("against a year before", Compare::Year.as_str()),
        ];
        let of = of.map(|(text, value)| Choice {
            text: text.to_owned(),
            href: self.to(&["cursor"], &[("compare", value)]),
            is_here: here == value,
        });
        of.into()
    }
}

/// Where the document of the `chart` ends before the request: the months of the whole request, as `read` gives them.
pub(super) async fn whole_of<D: ByMonth>(
    chart: &D,
    read: impl Future<Output = Result<D, ReadError>>,
) -> Result<Option<D>, ReadError> {
    match chart.goes_on() {
        true => read.await.map(Some),
        false => Ok(None),
    }
}

/// `month` and the range of it alone.
pub(super) fn of_one(month: &str) -> Option<(String, Range)> {
    let when = When::parse(month).ok()?;
    let range = Range {
        since: Since::At(when),
        until: Some(when),
    };
    Some((month.to_owned(), range))
}

/// The word of a period as a parameter.
pub(super) fn word(period: Period) -> &'static str {
    match period {
        Period::Day => "day",
        Period::Week => "week",
        Period::Month => "month",
    }
}

/// The Monday of the week of `day`: 1970-01-05 is the first one after the day 0.
pub(super) fn week_of(day: i64) -> i64 {
    day - (day - 4).rem_euclid(7)
}

/// The period of `day` as `since` and `until` take it: `2026-11` by month, else the day.
pub(super) fn start_of(period: Period, day: i64) -> String {
    match period {
        Period::Month => month_of(day),
        Period::Day | Period::Week => fmt::day(day),
    }
}

/// The month of `day`, `2026-11`.
pub(super) fn month_of(day: i64) -> String {
    let day = fmt::day(day);
    day.get(..7).unwrap_or(&day).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the newest months end with the days of the statistics and not with the calendar, so an installation that is
    // weeks behind drops no month that it has; `until` ends them before. Source of truth: the months counted by hand.
    #[test]
    fn the_newest_months_are_those_of_the_statistics() {
        let day = |day: &str| Date::parse_day(day).unwrap().days();
        let of = |query: &str, counted_to: Option<u16>| {
            let own = Own {
                path: "/stats/summary",
                address: Address::of(&params::pairs(query).unwrap()),
                today: day("2027-02-10"),
                page: params::Page::default(),
            };
            let of = (Period::Month, 24);
            let newest = own.newest_periods(Range::default(), of, counted_to);
            newest.map(|(first, _)| month_of(first))
        };
        let counted_to = u16::try_from(day("2026-12-09")).ok();
        assert_eq!(of("since=all", counted_to).as_deref(), Some("2025-01"));
        assert_eq!(of("since=all", None).as_deref(), Some("2025-03"));
        let until = of("since=all&until=2026-06", counted_to);
        assert_eq!(until.as_deref(), Some("2024-07"));
        assert_eq!(of("since=2026-01", counted_to), None);
    }
}
