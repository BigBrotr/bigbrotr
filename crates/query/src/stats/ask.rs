//! What a request asks of a statistics question: the periods, the kinds and the page, each checked, and the same filter
//! as the `cite` line prints it.

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{Compare, Link, ProblemField, Question};
use bigbrotr_core::shell_word;
use bigbrotr_core::time::{Date, DayOrMonth};
use bigbrotr_core::url::{RelayUrl, relay_path};

use crate::ReadError;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::filter::{MAX_VALUES, invalid};

/// The first month that is one: the tables of the monthly job hold the months before 2020 as 0, and those from 2040 on
/// as 1 (docs/spec/data.md#conventions).
pub(super) const FIRST_MONTH: u32 = 197_001;
/// The last month that a day number of 16 bits holds whole.
pub(super) const LAST_MONTH: u32 = 214_905;

/// An end of a range of `created_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Days since 1970-01-01.
    Day(u16),
    /// YYYYMM.
    Month(u32),
}

impl When {
    /// A day `2026-11-28` or a month `2026-11`, the two forms of a statistic (docs/spec/api.md#time-values).
    pub fn parse(text: &str) -> Result<When, String> {
        When::of(DayOrMonth::parse(text)?)
    }

    pub fn of(period: DayOrMonth) -> Result<When, String> {
        match period {
            DayOrMonth::Day(day) => day_number(day).map(When::Day),
            DayOrMonth::Month(first) => day_number(first).map(|day| When::Month(month_of(day))),
        }
    }

    fn is_valid(self) -> bool {
        match self {
            When::Day(_) => true,
            When::Month(m) => {
                (FIRST_MONTH..=LAST_MONTH).contains(&m) && (1..=12).contains(&(m % 100))
            }
        }
    }

    fn first(self) -> u16 {
        match self {
            When::Day(day) => day,
            When::Month(month) => first_day(month),
        }
    }

    fn last(self) -> u16 {
        match self {
            When::Day(day) => day,
            When::Month(month) => first_day(next_month(month)).saturating_sub(1),
        }
    }

    fn text(self) -> String {
        match self {
            When::Day(day) => date(day.into()),
            When::Month(month) => month_name(month),
        }
    }
}

/// The periods of an answer: those whose first day is from `since` to `until`, both included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub since: Option<When>,
    /// `None`: the day of the cut.
    pub until: Option<When>,
}

impl Range {
    /// One month, YYYYMM: `month=2026-11`.
    pub fn month(month: u32) -> Range {
        Range {
            since: Some(When::Month(month)),
            until: Some(When::Month(month)),
        }
    }

    pub(super) fn check(&self) -> Result<(), ReadError> {
        for (field, end) in [("since", self.since), ("until", self.until)] {
            if end.is_some_and(|w| !w.is_valid()) {
                let reason = "not a month from 1970-01 to 2149-05".to_owned();
                return Err(invalid(vec![ProblemField::new(field, reason)]));
            }
        }
        match (self.since, self.until) {
            (Some(since), Some(until)) if since.first() > until.last() => {
                Err(invalid(vec![ProblemField::new(
                    "since",
                    "after until".to_owned(),
                )]))
            }
            _ => Ok(()),
        }
    }

    /// The first days that a period of the answer can have, for an answer at the end of the insert day `cut`.
    pub(super) fn days(&self, cut: u16) -> (u16, u16) {
        (
            self.since.map_or(0, When::first),
            self.until.map_or(cut, When::last),
        )
    }

    /// The same as months, YYYYMM; the first is after the last when the range holds no first day of a month.
    pub(super) fn months(&self, cut: u16) -> (u32, u32) {
        let (from, to) = self.days(cut);
        let month = month_of(from);
        let is_first = first_day(month) == from;
        (
            if is_first { month } else { next_month(month) },
            month_of(to),
        )
    }
}

/// The insert day of `as_of`, `2026-12-09`, in days since 1970-01-01.
pub fn insert_day(text: &str) -> Result<u16, String> {
    let day = Date::parse_day(text).ok_or("not an insert day 2026-12-09")?;
    day_number(day)
}

/// The days since 1970-01-01 of a day that the statistics can hold.
pub fn day_number(day: Date) -> Result<u16, String> {
    u16::try_from(day.days()).map_err(|_| "not a day from 1970-01-01 to 2149-06-06".to_owned())
}

/// The page of an answer.
#[derive(Clone, Copy, Debug)]
pub struct Paging<'a> {
    pub limit: u16,
    /// The `next` of the page before.
    pub after: Option<&'a str>,
}

/// The kinds of a request, each once and in order; none asks for every kind.
pub(super) fn kinds(asked: &[u16]) -> Result<Vec<u16>, ReadError> {
    let mut kinds = asked.to_vec();
    kinds.sort_unstable();
    kinds.dedup();
    if kinds.len() > MAX_VALUES {
        let reason = format!("more than {MAX_VALUES} values");
        return Err(invalid(vec![ProblemField::new("kinds", reason)]));
    }
    Ok(kinds)
}

/// `kinds` for a question that leaves the restricted kinds out: one of them is refused by name, as an empty answer would
/// say that it has no event.
pub(super) fn unrestricted(asked: &[u16]) -> Result<Vec<u16>, ReadError> {
    let kinds = kinds(asked)?;
    match kinds.iter().find(|kind| Kind(**kind).is_restricted()) {
        Some(kind) => {
            let reason =
                format!("{kind} is not counted here: a relay gives it to its parties alone");
            Err(invalid(vec![ProblemField::new("kinds", reason)]))
        }
        None => Ok(kinds),
    }
}

/// A parameter of a request and its value.
type Arg = (&'static str, String);

/// The start values that the command of a `cite` line names all the same.
const START_WORDS: [(&str, &str); 2] = [("period", "day"), ("reference", "any")];

/// The filter of an answer as the answer says it: in words and as the arguments of the command that repeats it for the
/// `cite` line, and as the parameters of the path that does. The arguments are one text for one filter, so the cursor is
/// bound to them.
#[derive(Clone, Debug, Default)]
pub(super) struct Filter {
    object: Option<String>,
    words: Vec<String>,
    args: Vec<Arg>,
    /// The answer has numbers of the months that `compare` names too.
    pub(super) compare: Option<Compare>,
}

impl Filter {
    pub(super) fn word(&mut self, word: String) {
        self.words.push(word);
    }

    /// The parameter `name`, whose flag has hyphens in place of `_`.
    pub(super) fn arg(&mut self, name: &'static str, value: &str) {
        self.args.push((name, value.to_owned()));
    }

    /// The one thing that the question is about, before its filter.
    pub(super) fn object(&mut self, url: &str) {
        self.object = Some(url.to_owned());
    }

    pub(super) fn range(&mut self, range: &Range) {
        let (since, until) = (range.since.map(When::text), range.until.map(When::text));
        match (since, until) {
            (None, None) => {}
            (Some(month), Some(until))
                if month == until && matches!(range.since, Some(When::Month(_))) =>
            {
                self.arg("month", &month);
                self.word(month);
            }
            (since, until) => {
                for (name, end) in [("since", &since), ("until", &until)] {
                    if let Some(end) = end {
                        self.arg(name, end);
                    }
                }
                let [since, until] = [since, until].map(Option::unwrap_or_default);
                self.word(format!("{since}..{until}"));
            }
        }
    }

    pub(super) fn kinds(&mut self, kinds: &[u16]) {
        if !kinds.is_empty() {
            let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
            // `, ` and never `,`: two kinds must not read as one number with a thousands separator
            self.word(format!("kinds {}", kinds.join(", ")));
            self.arg("kinds", &kinds.join(","));
        }
    }

    /// The relay `url` of the parameter `name`, `relay_a`.
    pub(super) fn relay(&mut self, name: &'static str, url: &RelayUrl) {
        self.word(format!("{name} {}", url.as_str()));
        self.arg(name, url.as_str());
    }

    pub(super) fn compare(&mut self, compare: Option<Compare>) {
        if let Some(compare) = compare {
            self.word(format!("compare {}", compare.as_str()));
            self.arg("compare", compare.as_str());
        }
        self.compare = compare;
    }

    /// The read parameter `name` when it is not the start value: `cite` names the value of each one beside the filter.
    pub(super) fn read<T: PartialEq + ToString>(
        &mut self,
        name: &'static str,
        value: &T,
        start: &T,
    ) {
        if value != start {
            self.arg(name, &value.to_string());
        }
    }

    pub(super) fn words(&self) -> String {
        let words = self.words.join(", ");
        let parts = self
            .object
            .iter()
            .chain((!words.is_empty()).then_some(&words));
        parts.map(String::as_str).collect::<Vec<_>>().join(" ")
    }

    pub(super) fn args(&self) -> String {
        let object = self.object.iter().map(|url| shell_word(url).into_owned());
        let args = self.args.iter().map(|(name, value)| {
            let flag = name.replace('_', "-");
            format!("--{flag} {}", shell_word(value))
        });
        object.chain(args).collect::<Vec<_>>().join(" ")
    }

    /// The path of `question` with this filter: a page of a question has its name, `relay` that of its relay.
    pub(super) fn link(&self, question: Question) -> Link {
        let path = match &self.object {
            Some(url) => format!("/v1/stats/relays/{}", relay_path(url)),
            None => format!("/v1/stats/{}", question.word()),
        };
        let args = self.args.iter();
        let args = args.filter(|(name, value)| !START_WORDS.contains(&(*name, value)));
        args.fold(Link::to(path), |link, (name, value)| link.with(name, value))
    }
}

pub(super) fn next_month(month: u32) -> u32 {
    if month % 100 == 12 {
        month + 89
    } else {
        month + 1
    }
}

/// The first day (days since 1970-01-01) of a month, YYYYMM, from `FIRST_MONTH` on; the last day number for a month
/// that begins after it.
pub(super) fn first_day(month: u32) -> u16 {
    let year = i32::try_from(month / 100).unwrap_or(i32::MAX);
    Date::new(year, month % 100, 1)
        .and_then(|first| day_number(first).ok())
        .unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: the first day of each month from 1970-01 to 2149-06 has the date `YYYY-MM-01`, and `month_of` gives the
    // month back; the last day of a month is the one before the next month. Source of truth: `date`, which has its own
    // test against GNU date.
    #[test]
    fn months_and_days() {
        let mut month = FIRST_MONTH;
        while month <= next_month(LAST_MONTH) {
            let day = first_day(month);
            assert_eq!(date(day.into()), format!("{}-01", month_name(month)));
            assert_eq!(month_of(day), month);
            if month > FIRST_MONTH {
                assert_eq!(month_of(day - 1), month_of(first_day(month) - 1));
                assert_eq!(next_month(month_of(day - 1)), month);
            }
            month = next_month(month);
        }
        assert_eq!(
            When::Month(202_402).last() - When::Month(202_402).first(),
            28
        );
    }

    // Property: a day and a month read as the period they name, and no other time value is a period of a statistic: seconds,
    // an instant, a span, `now`, a day before 1970 or after the last day number. Source of truth:
    // docs/spec/api.md#time-values; the day numbers are `date -u -d <day> +%s` / 86400.
    #[test]
    fn day_or_month() {
        assert_eq!(When::parse("2026-11-28"), Ok(When::Day(20_785)));
        assert_eq!(When::parse("2026-11"), Ok(When::Month(202_611)));
        assert_eq!(When::parse("1970-01-01"), Ok(When::Day(0)));
        assert_eq!(When::parse("2149-06-06"), Ok(When::Day(u16::MAX)));
        assert_eq!(insert_day("2026-12-09"), Ok(20_796));
        for text in [
            "1795874591",
            "2026-11-28T14:03:11Z",
            "24h",
            "now",
            "",
            "1969-12-31",
            "1969-12",
            "2149-06-07",
            "2026-02-30",
            "2026-13",
        ] {
            assert!(When::parse(text).is_err(), "{text}");
            assert!(insert_day(text).is_err(), "{text}");
        }
        assert!(insert_day("2026-11").is_err(), "a month is no insert day");
    }

    // Property: a range holds the periods that begin in it: a month belongs to it when its first day does, so a range
    // inside one month holds none. Source of truth: docs/spec/api.md#res-stats, "Which periods an answer holds".
    #[test]
    fn range_by_first_day() {
        let cut = first_day(202_612) + 8;
        let day = |m: u32, d: u16| When::Day(first_day(m) + d - 1);
        let range = |since, until| Range { since, until };
        assert_eq!(Range::default().months(cut), (197_001, 202_612));
        assert_eq!(Range::default().days(cut), (0, cut));
        assert_eq!(Range::month(202_611).months(cut), (202_611, 202_611));
        let inside = range(Some(day(202_611, 15)), Some(day(202_611, 20)));
        assert_eq!(inside.months(cut), (202_612, 202_611));
        let from = range(Some(day(202_611, 1)), Some(day(202_612, 1)));
        assert_eq!(from.months(cut), (202_611, 202_612));

        for (range, field) in [
            (Range::month(202_613), "since"),
            (Range::month(202_600), "since"),
            (Range::month(196_912), "since"),
            (range(None, Some(When::Month(214_906))), "until"),
            (
                range(Some(day(202_612, 1)), Some(When::Month(202_611))),
                "since",
            ),
        ] {
            let problem = range.check().unwrap_err().problem();
            assert_eq!(problem.kind, "/docs/problems#invalid-filter");
            assert_eq!(problem.errors[0].field, field, "{range:?}");
        }
        inside.check().unwrap();
    }
}
