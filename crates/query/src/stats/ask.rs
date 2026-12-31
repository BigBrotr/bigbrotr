//! What a request asks of a statistics question: the periods, the kinds and the page, each checked, and the same filter
//! as the `cite` line prints it.

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{AnswerRange, Compare, Link, Period, ProblemField, Question};
use bigbrotr_core::shell_word;
use bigbrotr_core::time::{Date, DayOrMonth};
use bigbrotr_core::url::{RelayUrl, relay_path};

use super::groups::Sort;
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

/// Where the periods of an answer begin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Since {
    /// Not given: the last `RECENT_DAYS` days, or the last `RECENT_MONTHS` months of an answer by week or month.
    #[default]
    Recent,
    /// `all`: at the first period that there is.
    All,
    At(When),
}

/// The word of `Since::All`.
const ALL: &str = "all";
const RECENT_DAYS: u16 = 30;
const RECENT_MONTHS: u32 = 12;

impl Since {
    /// The form of `When`, or `all`.
    pub fn parse(text: &str) -> Result<Since, String> {
        if text == ALL {
            return Ok(Since::All);
        }
        let when = When::parse(text);
        when.map(Since::At).map_err(|e| format!("{e}, or all"))
    }

    pub(super) fn is_named(self) -> bool {
        self.at().is_some()
    }

    pub fn at(self) -> Option<When> {
        match self {
            Since::At(when) => Some(when),
            Since::Recent | Since::All => None,
        }
    }

    fn text(self) -> Option<String> {
        match self {
            Since::Recent => None,
            Since::All => Some(ALL.to_owned()),
            Since::At(when) => Some(when.text()),
        }
    }
}

/// The periods of an answer: those whose first day is from `since` to `until`, both included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub since: Since,
    /// `None`: the day of the cut.
    pub until: Option<When>,
}

impl Range {
    /// One month, YYYYMM: `month=2026-11`.
    pub fn month(month: u32) -> Range {
        Range {
            since: Since::At(When::Month(month)),
            until: Some(When::Month(month)),
        }
    }

    /// The range of an answer by `period` with its start written out, for an answer at the end of the insert day `cut`.
    pub(super) fn with_its_start(self, period: Period, cut: u16) -> Range {
        if self.since != Since::Recent {
            return self;
        }
        let to = self.until.map_or(cut, When::last);
        let first_month = months_before(month_of(to), RECENT_MONTHS - 1).max(FIRST_MONTH);
        let (since, until) = match period {
            Period::Day => {
                let first = to.saturating_sub(RECENT_DAYS - 1);
                (When::Day(first), When::Day(to))
            }
            Period::Week => (When::Day(first_day(first_month)), When::Day(to)),
            Period::Month => (When::Month(first_month), When::Month(month_of(to))),
        };
        Range {
            since: Since::At(since),
            until: self.until.or(Some(until)),
        }
    }

    /// The first and the last period, for a document of the insert day `cut`; `None`: the first one that there is.
    pub(super) fn ends(&self, period: Period, cut: u16) -> (Option<String>, String) {
        let of_cut = || match period {
            Period::Month => When::Month(month_of(cut)),
            Period::Day | Period::Week => When::Day(cut),
        };
        let until = self.until.unwrap_or_else(of_cut);
        (self.since.at().map(When::text), until.text())
    }

    pub(super) fn check(&self) -> Result<(), ReadError> {
        for (field, end) in [("since", self.since.at()), ("until", self.until)] {
            if end.is_some_and(|w| !w.is_valid()) {
                let reason = "not a month from 1970-01 to 2149-05".to_owned();
                return Err(invalid(vec![ProblemField::new(field, reason)]));
            }
        }
        match (self.since.at(), self.until) {
            (Some(since), Some(until)) if since.first() > until.last() => {
                Err(invalid(vec![ProblemField::new(
                    "since",
                    "it is after until".to_owned(),
                )]))
            }
            _ => Ok(()),
        }
    }

    /// The first days that a period of the answer can have, for an answer at the end of the insert day `cut`.
    pub(super) fn days(&self, cut: u16) -> (u16, u16) {
        (
            self.since.at().map_or(0, When::first),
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
        let reason = format!("it has more than {MAX_VALUES} values");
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
#[derive(Clone, Debug)]
pub(super) struct Filter {
    object: Option<String>,
    words: Vec<Part<String>>,
    args: Vec<Part<Arg>>,
    /// What was asked for; the period is that of the answer.
    pub(super) range: Range,
    pub(super) period: Period,
    /// The answer has numbers of the months that `compare` names too.
    pub(super) compare: Option<Compare>,
}

/// A part of the filter, in its place.
#[derive(Clone, Debug)]
enum Part<T> {
    One(T),
    /// That of `Filter::range`: only the day of the answer says where a range with no start begins.
    Range,
}

impl Filter {
    pub(super) fn new(period: Period) -> Filter {
        Filter {
            object: None,
            words: Vec::new(),
            args: Vec::new(),
            range: Range::default(),
            period,
            compare: None,
        }
    }

    pub(super) fn word(&mut self, word: String) {
        self.words.push(Part::One(word));
    }

    /// The parameter `name`, whose flag has hyphens in place of `_`.
    pub(super) fn arg(&mut self, name: &'static str, value: &str) {
        self.args.push(Part::One((name, value.to_owned())));
    }

    /// The one thing that the question is about, before its filter.
    pub(super) fn object(&mut self, url: &str) {
        self.object = Some(url.to_owned());
    }

    pub(super) fn range(&mut self, range: &Range) {
        self.range = *range;
        self.words.push(Part::Range);
        self.args.push(Part::Range);
    }

    /// The range in words, and as parameters.
    fn of_range(&self) -> (Option<String>, Vec<Arg>) {
        let is_all = self.range.since == Since::All;
        let (since, until) = (self.range.since.text(), self.range.until.map(When::text));
        match (since, until) {
            (None, None) => (None, Vec::new()),
            (Some(all), None) if is_all => (Some("all periods".to_owned()), vec![("since", all)]),
            (Some(month), Some(until))
                if month == until && matches!(self.range.since, Since::At(When::Month(_))) =>
            {
                (Some(month), vec![("month", until)])
            }
            (since, until) => {
                let args = [("since", since.clone()), ("until", until.clone())].into_iter();
                let args = args.filter_map(|(name, end)| Some((name, end?))).collect();
                let since = since.filter(|_| !is_all);
                let [since, until] = [since, until].map(Option::unwrap_or_default);
                (Some(format!("{since}..{until}")), args)
            }
        }
    }

    /// The periods of the answer to `question`, `range` being this one with its start written out, and the command that
    /// gives all of them when the request named no start. `day`: the last insert day of the answer.
    pub(super) fn answer_range(&self, question: Question, range: Range, day: u16) -> AnswerRange {
        let wider = Range {
            since: Since::All,
            ..self.range
        };
        let wider = (self.range.since == Since::Recent).then(|| {
            let as_of = question.per_insert_day().then(|| date(day.into()));
            question.command(&self.with(wider).args(), as_of.as_deref())
        });
        let (since, until) = range.ends(self.period, day);
        AnswerRange {
            since,
            until,
            wider,
        }
    }

    /// The same filter with `range` in place of its own.
    pub(super) fn with(&self, range: Range) -> Filter {
        Filter {
            range,
            ..self.clone()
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

    /// The most events first, in place of the order of the periods.
    pub(super) fn sort(&mut self, sort: Sort) {
        if sort == Sort::Events {
            self.word("sort events".to_owned());
            self.arg("sort", "events");
        }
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
        let range: Vec<String> = self.of_range().0.into_iter().collect();
        let words = with_range(&self.words, &range).join(", ");
        let parts = self
            .object
            .iter()
            .chain((!words.is_empty()).then_some(&words));
        parts.map(String::as_str).collect::<Vec<_>>().join(" ")
    }

    pub(super) fn args(&self) -> String {
        let object = self.object.iter().map(|url| shell_word(url).into_owned());
        let args = with_range(&self.args, &self.of_range().1);
        let args = args.iter().map(|(name, value)| {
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
        let args = with_range(&self.args, &self.of_range().1).into_iter();
        let args = args.filter(|(name, value)| !START_WORDS.contains(&(*name, value)));
        args.fold(Link::to(path), |link, (name, value)| {
            link.with(name, &value)
        })
    }
}

/// `parts` with `range` in its place.
fn with_range<T: Clone>(parts: &[Part<T>], range: &[T]) -> Vec<T> {
    let parts = parts.iter().flat_map(|part| match part {
        Part::One(one) => std::slice::from_ref(one),
        Part::Range => range,
    });
    parts.cloned().collect()
}

pub(super) fn next_month(month: u32) -> u32 {
    if month % 100 == 12 {
        month + 89
    } else {
        month + 1
    }
}

fn months_before(month: u32, n: u32) -> u32 {
    let months = (month / 100 * 12 + month % 100 - 1).saturating_sub(n);
    months / 12 * 100 + months % 12 + 1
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
        let range = |since: Option<When>, until| Range {
            since: since.map_or(Since::All, Since::At),
            until,
        };
        let all = range(None, None);
        assert_eq!(all.months(cut), (197_001, 202_612));
        assert_eq!(all.days(cut), (0, cut));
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
    // stats::recent_by_default, the periods. Property: with no start an answer by day has the 30 days up to its end, and one
    // by week or month the 12 months up to it, the month of the end with them, over the end of a year and at the first
    // month that a table holds; `all` and a start of the request stay as they are. The words and the arguments of the
    // citation name the start. Source of truth: docs/spec/api.md#res-stats, "Which periods an answer holds"; the days by
    // hand.
    #[test]
    fn recent_by_default() {
        let cut = first_day(202_612) + 8;
        let recent = Range::default();
        let day = recent.with_its_start(Period::Day, cut);
        assert_eq!(day.days(cut), (first_day(202_611) + 9, cut));
        assert_eq!(day.ends(Period::Day, cut).0.as_deref(), Some("2026-11-10"));
        for period in [Period::Week, Period::Month] {
            let of = recent.with_its_start(period, cut);
            assert_eq!(of.months(cut), (202_601, 202_612), "{period:?}");
        }
        let until = |month| Range {
            until: Some(When::Month(month)),
            ..recent
        };
        let of = until(202_602).with_its_start(Period::Month, cut);
        assert_eq!(of.months(cut), (202_503, 202_602));
        let of = until(202_602).with_its_start(Period::Day, cut);
        assert_eq!(
            of.days(cut),
            (first_day(202_603) - 30, first_day(202_603) - 1)
        );
        let of = until(197_002).with_its_start(Period::Month, cut);
        assert_eq!(of.months(cut), (FIRST_MONTH, 197_002));
        for range in [
            Range::month(202_611),
            Range {
                since: Since::All,
                until: None,
            },
        ] {
            assert_eq!(range.with_its_start(Period::Day, cut), range);
        }

        let mut filter = Filter::new(Period::Day);
        filter.arg("period", "day");
        filter.range(&recent);
        filter.kinds(&[1]);
        assert_eq!(filter.args(), "--period day --kinds 1");
        let named = filter.with(day);
        assert_eq!(named.words(), "2026-11-10..2026-12-09, kinds 1");
        assert_eq!(
            named.args(),
            "--period day --since 2026-11-10 --until 2026-12-09 --kinds 1"
        );
        let wider = |question| filter.answer_range(question, day, cut).wider;
        let every = |word| format!("bigbrotr stats {word} --period day --since all --kinds 1");
        let as_of = format!("{} --as-of 2026-12-09", every("events"));
        assert_eq!(wider(Question::Events), Some(as_of));
        assert_eq!(wider(Question::Authors), Some(every("authors")));
        let all = filter.with(Range {
            since: Since::All,
            until: None,
        });
        assert_eq!(all.words(), "all periods, kinds 1");
        assert_eq!(
            all.answer_range(Question::Events, all.range, cut).wider,
            None
        );
        assert_eq!(Since::parse("all"), Ok(Since::All));
        assert_eq!(Since::parse("2026-11"), Ok(Since::At(When::Month(202_611))));
        assert!(Since::parse("every").unwrap_err().ends_with(", or all"));
    }
}
