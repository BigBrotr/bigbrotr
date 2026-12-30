//! The numbers of a question by day, week or month: its answer, and how much of the
//! relays the months are of.

use askama::Template;
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{Against, Compare, MonthCoverage, Period};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;

use super::Answered;
use super::own::{Own, month_of};
use super::periods::{Point, State, coverage_of, is_low};
use crate::web::blocks::{Answer, Shown, failed};
use crate::web::fmt::{self, Reading};
use crate::web::head::Context;
use crate::web::home::month_said;
use crate::web::html::Html;

/// How two months of `coverage` stand beside each other. `has_changed`: the flag of the document.
pub(super) fn reading(
    coverage: &[MonthCoverage],
    (then, now): (&str, &str),
    has_changed: bool,
) -> Reading {
    let of_month = |month| coverage_of(coverage, month).map(|of| of.low_coverage);
    let [then, now] = [then, now].map(|month| is_low(of_month(month)));
    Reading::of((then, now), has_changed)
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

/// The number of the month of the answer (`Own::month_of_answer`).
pub(super) struct AnswerMonth<'a> {
    /// `2026-11`.
    pub month: &'a str,
    /// Its number and what it stands against; none for a month that has no number.
    pub now: Result<Option<(u64, Option<Then>)>, &'a ReadError>,
    pub state: State,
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
    /// The other number of the month, with its words.
    pub also: Option<(Html, String)>,
}

impl Said<'_> {
    /// The number of the month `of`, with that of the period that ended last or still runs beside it. `points`: those of
    /// the chart.
    pub(super) fn answer(
        &self,
        points: &[Point],
        of: Option<&AnswerMonth<'_>>,
    ) -> Option<Answered> {
        let of = of?;
        let (value, then) = match &of.now {
            Ok(now) => now.as_ref()?,
            Err(e) => {
                let of = format!("{} of {}", self.of, month_said(of.month));
                return Some(failed(Some(&of), e).into());
            }
        };
        let newest = points.last().and_then(|point| {
            let month = month_of(point.start);
            let day = fmt::day_said(point.start);
            let words = match (self.period, point.state) {
                (Period::Day, state) => format!("on {day}{}", state.words()),
                (Period::Week, state) => format!("in the week of {day}{}", state.words()),
                (Period::Month, State::Running { .. }) if month != of.month => {
                    format!("in {}{}", month_said(&month), point.state.words())
                }
                (Period::Month, _) => return None,
            };
            Some((fmt::number(point.value), words))
        });
        // a month that runs stands against none: it has fewer days
        let change = then.as_ref().filter(|_| !of.state.is_running());
        let answer = Answer {
            value: Shown::Count(*value),
            words: fmt::said(&format!(
                "{} in {}{}",
                (self.what)(*value),
                month_said(of.month),
                of.state.words()
            )),
            change: change.map(|then| fmt::against(*value, then.value, &then.month, then.reading)),
            also: self.also.iter().cloned().chain(newest).collect(),
        };
        Some(answer.into())
    }
}

/// The heads of the two columns of a request with `compare`.
pub(super) fn heads(compare: Option<Compare>) -> Vec<String> {
    let of = compare.map(then_name);
    of.map_or_else(Vec::new, |of| vec![of.to_owned(), "change".to_owned()])
}

/// The name of the other period of a request with `compare`.
pub(super) fn then_name(compare: Compare) -> &'static str {
    match compare {
        Compare::Previous => "the period before",
        Compare::Year => "a year before",
    }
}

/// The number of the other period, for the chart.
pub(super) fn then_drawn<C>(of: Option<&Against<C>>, value: impl Fn(&C) -> f64) -> Option<f64> {
    of?.compared.as_ref().map(value)
}

/// The same for a share, where a change would read as points.
pub(super) fn heads_of_share(compare: Option<Compare>) -> Vec<String> {
    let mut heads = heads(compare);
    if let Some(change) = heads.last_mut() {
        "relative change".clone_into(change);
    }
    heads
}

/// The share of the other month under the answer: "October: 21.4 %". `of`: its month and its share.
pub(super) fn share_then<C>(
    against: Option<&Against<C>>,
    compare: Option<Compare>,
    of: impl Fn(&C) -> (String, f64),
) -> Option<Html> {
    let against = against?;
    let (month, share) = against.compared.as_ref().map(of)?;
    let month = then_said(&format!("{month}-01"), compare);
    let why = if against.coverage_changed {
        format!(", {}", fmt::APART)
    } else {
        String::new()
    };
    Some(fmt::said(&format!("{month}: {}{why}", percent(share))))
}

/// `21.4 %`, as the numbers of a chart print a share; nothing for one that is no number.
pub(super) fn percent(share: f64) -> String {
    fmt::percent(share).map_or_else(String::new, |share| format!("{share} %"))
}

/// Their cells: the number of the other period, and the change on it, which is that of the document.
pub(super) fn against<C>(of: Option<&Against<C>>, value: impl Fn(&C) -> String) -> Vec<String> {
    let Some(of) = of else {
        return Vec::new();
    };
    let change = match of.change {
        Some(_) if of.coverage_changed => fmt::APART.to_owned(),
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
    /// The relays that covered it, and those that were collected; `None`: history asked none of them for it.
    pub relays: Option<(u64, u64)>,
    pub is_low: bool,
    /// The coverage is that of one kind.
    pub kind: Option<u16>,
}

impl<'a> Denominator<'a> {
    /// `None`: the month has no number (`has_number`) and no coverage, so there is nothing to say of its relays.
    pub(super) fn of(
        coverage: &[MonthCoverage],
        month: &'a str,
        has_number: bool,
    ) -> Option<Denominator<'a>> {
        let of = coverage_of(coverage, month);
        (has_number || of.is_some()).then(|| Denominator {
            month,
            relays: of.map(|of| (of.relays_covered, of.relays_collected)),
            is_low: is_low(of.map(|of| of.low_coverage)),
            kind: None,
        })
    }

    /// The line under a chart.
    pub(super) fn line(&self, context: &Context) -> Html {
        #[derive(Template)]
        #[template(
            source = r#"{% match relays %}{% when None %}No relay was asked for the history of {{ month }}{% when Some((_, 0)) %}No relay was collected in {{ month }}{% when Some((covered, collected)) %}{{ fmt::number(covered) }} of {{ fmt::number(collected) }} collected relays {% if let Some(href) = href %}<a href="{{ href }}">covered</a>{% else %}covered{% endif %} {{ month }}{% endmatch %}{% if let Some(kind) = kind %} for kind {{ kind }}{% endif %}{% if is_low %}: low coverage{% endif %}"#,
            ext = "html"
        )]
        struct ReadFrom {
            relays: Option<(u64, u64)>,
            href: Option<String>,
            month: String,
            kind: Option<Html>,
            is_low: bool,
        }
        Html::of(&ReadFrom {
            relays: self.relays,
            href: context.to("/coverage", &format!("?month={}", self.month)),
            month: month_said(self.month),
            kind: self.kind.map(|kind| context.kind_link(kind)),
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
    let name = |word| {
        let of = Family::ALL.into_iter().find(|of| of.as_str() == word);
        of.map_or(word, |of| of.name())
    };
    let families: Vec<&str> = of("family").into_iter().map(name).collect();
    // the name of a family can have a comma of its own
    let (one, many, words, between) = if families.is_empty() {
        let mut kinds = of("kinds");
        kinds.sort_by_key(|kind| kind.trim().parse::<u16>().ok());
        kinds.dedup();
        ("kind", "kinds", kinds, ", ")
    } else {
        ("the family", "the families", families, "; ")
    };
    match words.len() {
        0 => None,
        1 => Some(format!("{one} {}", words.join(between))),
        n if n > NAMED => {
            let first = words.get(..NAMED)?.join(between);
            let more = u64::try_from(n - NAMED).unwrap_or_default();
            Some(format!("{many} {first} and {} more", fmt::count(more)))
        }
        _ => Some(format!("{many} {}", words.join(between))),
    }
}
