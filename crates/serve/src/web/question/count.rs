//! The numbers of a question by day, week or month: its answer, which is that of the last closed month, and how much of the
//! relays the months are of.

use askama::Template;
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{Against, Compare, MonthCoverage, Period};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;

use super::own::{Own, month_of};
use crate::web::blocks::{Answer, failed};
use crate::web::chart::Value;
use crate::web::fmt::{self, Reading};
use crate::web::head::Context;
use crate::web::home::{last_month, month_said};
use crate::web::html::Html;

/// A period of a question.
pub(super) struct Point {
    /// Its first day, days since 1970-01-01.
    pub start: i64,
    pub value: u64,
    pub is_low: bool,
    /// How its month was read is known.
    pub is_covered: bool,
    pub is_closed: bool,
}

/// What a point needs to know of its document.
#[derive(Clone, Copy)]
pub(super) struct Months<'a> {
    pub period: Period,
    /// The last insert day of the numbers, `2026-12-09`.
    pub as_of: &'a str,
    pub coverage: &'a [MonthCoverage],
}

impl Months<'_> {
    /// The point of the period that starts on `start`, `2026-11-01`.
    pub(super) fn point(&self, start: &str, value: u64) -> Option<Point> {
        let day = Date::parse_day(start)?.days();
        let of = coverage_of(self.coverage, start);
        Some(Point {
            start: day,
            value,
            is_low: of.is_some_and(|of| of.low_coverage),
            is_covered: of.is_some(),
            is_closed: self.is_closed(start),
        })
    }

    /// The period that starts on `start` has ended.
    pub(super) fn is_closed(&self, start: &str) -> bool {
        let end = Date::parse_day(self.as_of).map_or(0, Date::days);
        match self.period {
            Period::Day => true,
            Period::Week => Date::parse_day(start).is_some_and(|day| day.days() + 6 <= end),
            Period::Month => {
                let last = last_month(self.as_of);
                start
                    .get(..7)
                    .zip(last.as_deref())
                    .is_some_and(|(month, last)| month <= last)
            }
        }
    }
}

impl Point {
    /// The point as a chart draws it.
    pub(super) fn drawn(&self) -> (i64, Value) {
        (self.start, self.drawn_as(fmt::float(self.value)))
    }

    pub(super) fn drawn_as(&self, value: f64) -> Value {
        match (self.is_closed, self.is_low) {
            (false, _) => Value::so_far(value),
            (true, true) => Value::Low(value),
            (true, false) => Value::Whole(value),
        }
    }
}

/// How the month of `start` was read; `None`: not known.
pub(super) fn coverage_of<'a>(
    coverage: &'a [MonthCoverage],
    start: &str,
) -> Option<&'a MonthCoverage> {
    let month = start.get(..7).unwrap_or(start);
    coverage.iter().find(|of| of.month == month)
}

/// Beside a number of a month that few relays gave.
pub(super) fn low(is_low: bool) -> &'static str {
    if is_low { " (low coverage)" } else { "" }
}

/// How two months of `coverage` stand beside each other. `has_changed`: the flag of the document.
pub(super) fn reading(
    coverage: &[MonthCoverage],
    (then, now): (&str, &str),
    has_changed: bool,
) -> Reading {
    match [then, now].map(|month| coverage_of(coverage, month)) {
        [Some(then), Some(now)] => Reading::of((then.low_coverage, now.low_coverage), has_changed),
        _ => Reading::Unknown,
    }
}

/// `November`, for the month before; `November 2025`, for a year before.
pub(super) fn then_said(start: &str, compare: Option<Compare>) -> String {
    let Some(day) = Date::parse_day(start) else {
        return start.to_owned();
    };
    let (year, month, _) = fmt::civil(day.days());
    match compare {
        Some(Compare::Year) => fmt::month_said(year, month),
        _ => fmt::month_name(month).to_owned(),
    }
}

/// The number of the last closed month of the request.
pub(super) struct LastMonth<'a> {
    /// `2026-11`.
    pub month: &'a str,
    /// Its number and what it stands against; none for a month that has no number.
    pub now: Result<Option<(u64, Option<Then>)>, &'a ReadError>,
    pub is_low: bool,
}

/// The same number of another month.
pub(super) struct Then {
    pub value: u64,
    /// The words of its month.
    pub month: String,
    pub reading: Reading,
}

/// How a question says its counts.
pub(super) struct Said<'a> {
    pub period: Period,
    /// The words after the number `n`: "events seen".
    pub what: &'a dyn Fn(u64) -> String,
    /// "The events", in a sentence that says why there is none.
    pub of: &'a str,
    /// The other number of the last closed month, with its words.
    pub also: Option<(Html, String)>,
}

impl Said<'_> {
    /// The number of the last closed month; while it has none, that of the last period that has one.
    pub(super) fn answer(&self, points: &[Point], month: Option<&LastMonth<'_>>) -> Option<Html> {
        let Some(of) = month else {
            return self.last_period(points);
        };
        let (value, then) = match &of.now {
            Ok(Some(now)) => now,
            Ok(None) => return self.last_period(points),
            Err(e) => {
                let of = format!("{} of {}", self.of, month_said(of.month));
                return Some(failed(&of, e));
            }
        };
        let newest = points.last().and_then(|point| {
            let words = match (self.period, point.is_closed) {
                (Period::Day, _) => {
                    format!("on {}{}", fmt::day_said(point.start), low(point.is_low))
                }
                (Period::Week, true) => format!("in the week of {}", fmt::day_said(point.start)),
                (_, false) => format!("in {} so far", self.said(point)),
                (Period::Month, true) => return None,
            };
            Some((fmt::number(point.value), words))
        });
        let change = then
            .as_ref()
            .map(|then| fmt::against(*value, then.value, &then.month, then.reading));
        let answer = Answer {
            value: fmt::rounded(*value),
            words: fmt::said(&format!(
                "{} in {}{}",
                (self.what)(*value),
                month_said(of.month),
                low(of.is_low)
            )),
            change,
            also: self.also.iter().cloned().chain(newest).collect(),
        };
        Some(answer.into())
    }

    /// The period of `point`, in words.
    fn said(&self, point: &Point) -> String {
        match self.period {
            Period::Day => fmt::day_said(point.start),
            Period::Week => format!("the week of {}", fmt::day_said(point.start)),
            Period::Month => month_said(&month_of(point.start)),
        }
    }

    /// The number of the last period that has one, while the last closed month has none.
    fn last_period(&self, points: &[Point]) -> Option<Html> {
        let last = points.last()?;
        let on = if self.period == Period::Day {
            "on"
        } else {
            "in"
        };
        let so_far = if last.is_closed { "" } else { " so far" };
        let before = points.iter().rev().nth(1);
        let before = before.filter(|p| self.period == Period::Day && p.start + 1 == last.start);
        let answer = Answer {
            value: fmt::rounded(last.value),
            words: fmt::said(&format!(
                "{} {on} {}{so_far}{}",
                (self.what)(last.value),
                self.said(last),
                low(last.is_low)
            )),
            change: before.map(|before| {
                let day = fmt::day_short(before.start);
                let reading = if last.is_covered {
                    Reading::of((before.is_low, last.is_low), false)
                } else {
                    Reading::Unknown
                };
                fmt::against(last.value, before.value, &day, reading)
            }),
            also: Vec::new(),
        };
        Some(answer.into())
    }
}

/// The heads of the two columns of a request with `compare`.
pub(super) fn heads(compare: Option<Compare>) -> Vec<String> {
    let of = match compare {
        None => return Vec::new(),
        Some(Compare::Previous) => "the period before",
        Some(Compare::Year) => "a year before",
    };
    vec![of.to_owned(), "change".to_owned()]
}

/// Their cells: the number of the other period, and the change on it, which is that of the document.
pub(super) fn against<C>(of: Option<&Against<C>>, value: impl Fn(&C) -> String) -> Vec<String> {
    let Some(of) = of else {
        return Vec::new();
    };
    let change = match of.change {
        Some(_) if of.coverage_changed => "read from other relays".to_owned(),
        Some(change) => signed(change),
        None => String::new(),
    };
    vec![of.compared.as_ref().map(value).unwrap_or_default(), change]
}

/// `+4.0 %`.
pub(super) fn signed(change: f64) -> String {
    let sign = if change > 0.0 { "+" } else { "" };
    fmt::percent(change).map_or_else(String::new, |percent| format!("{sign}{percent} %"))
}

/// Of how many relays the numbers of a month are.
pub(super) struct Denominator<'a> {
    pub month: &'a str,
    pub covered: u64,
    pub collected: u64,
    pub is_low: bool,
    /// The coverage is that of one kind.
    pub kind: Option<u16>,
}

impl<'a> Denominator<'a> {
    pub(super) fn of(coverage: &'a [MonthCoverage], month: &str) -> Option<Denominator<'a>> {
        let of = coverage_of(coverage, month)?;
        Some(Denominator {
            month: &of.month,
            covered: of.relays_covered,
            collected: of.relays_collected,
            is_low: of.low_coverage,
            kind: None,
        })
    }

    /// The line under a chart.
    pub(super) fn line(&self, context: &Context) -> Html {
        #[derive(Template)]
        #[template(
            source = r#"{{ covered }} of {{ collected }} collected relays {% if let Some(href) = href %}<a href="{{ href }}">covered</a>{% else %}covered{% endif %} {{ month }}{% if let Some(kind) = kind %} for kind {{ kind }}{% endif %}{% if is_low %}: low coverage{% endif %}"#,
            ext = "html"
        )]
        struct ReadFrom {
            covered: Html,
            collected: Html,
            href: Option<String>,
            month: String,
            kind: Option<Html>,
            is_low: bool,
        }
        Html::of(&ReadFrom {
            covered: fmt::number(self.covered),
            collected: fmt::number(self.collected),
            href: context.to("/coverage", &format!("?month={}", self.month)),
            month: month_said(self.month),
            kind: self.kind.map(|kind| Html::text(&kind.to_string())),
            is_low: self.is_low,
        })
    }
}

/// `kind 1 text note`.
pub(super) fn kind_said(kind: u16) -> String {
    format!("kind {kind} {}", Kind(kind).name())
        .trim_end()
        .to_owned()
}

/// `kind 1`, `kinds 1, 7`, `the family note`: what a request leaves of every kind.
pub(super) fn of_which(own: &Own) -> Option<String> {
    /// The kinds or families that the words of the page name; the form has them all.
    const NAMED: usize = 8;
    let of = |name| -> Vec<&str> {
        own.address
            .values(name)
            .flat_map(|v| v.split(','))
            .collect()
    };
    let families = of("family");
    let (one, many, words) = if families.is_empty() {
        let mut kinds = of("kinds");
        kinds.sort_by_key(|kind| kind.trim().parse::<u16>().ok());
        kinds.dedup();
        ("kind", "kinds", kinds)
    } else {
        ("the family", "the families", families)
    };
    match words.len() {
        0 => None,
        1 => Some(format!("{one} {}", words.join(", "))),
        n if n > NAMED => {
            let first = words.get(..NAMED)?.join(", ");
            let more = u64::try_from(n - NAMED).unwrap_or_default();
            Some(format!("{many} {first} and {} more", fmt::count(more)))
        }
        _ => Some(format!("{many} {}", words.join(", "))),
    }
}
