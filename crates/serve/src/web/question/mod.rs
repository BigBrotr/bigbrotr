//! The page of one statistics question (docs/spec/web.md#stats-page), with its parts in the one order that every question
//! has: the question, its answer, what can be changed, one chart, what it is made of, the closed parts. A question gives
//! its numbers as a `Question`; where the page is, what its words mean, how old its numbers are and how to cite them
//! are said here.

mod events;
mod over_time;

use askama::Template;
use bigbrotr_core::doc::{
    Citation, Complete, METHODS, MissingWord, ProblemField, QUESTIONS, Rebuilding, StatsQuestion,
    Theme,
};
use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use bigbrotr_query::ReadError;
use bigbrotr_query::missing::{self, Part};

use super::address::Address;
use super::blocks::{Choices, Field, Info, Notice, Title, Tone};
use super::chart::Chart;
use super::fmt::{self, DAY_MS, To};
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Cited, Page, Place};
use super::state;

pub(super) use events::{PATH as EVENTS, events};
use over_time::{Earlier, OverTime};

/// The page of the catalogue of the questions.
const INDEX: &str = "/stats";
/// The parameters that no link to another period keeps.
const TIMES: [&str; 4] = ["since", "until", "month", "cursor"];
/// The statistics of a day have this time after it, a start value: a day that is not there before is not late.
const LATE_MS: i64 = 6 * 60 * 60 * 1000;

/// What a question has of its own.
struct Question<'a> {
    /// The word of its document after `stats.`.
    name: &'static str,
    /// The route of the page, and of its document under `/v1`.
    path: &'static str,
    /// The parameters of the request, those of the document.
    address: &'a Address,
    /// The one large number; none where the record has no number yet.
    answer: Option<Html>,
    /// What stands in the place of numbers that are not there.
    notices: Vec<Html>,
    /// The values of the request that cannot be read.
    errors: &'a [ProblemField],
    /// Over the chart: the period, by month or by day, the kind.
    choices: Choices,
    /// The parameters of the question, for the values that no choice has.
    fields: Vec<Field>,
    chart: Option<OverTime>,
    /// The cursor of the periods after those of the chart.
    next: Option<&'a str>,
    /// One line under the chart: of how many relays the numbers are.
    under: Option<Html>,
    /// What the answer is made of, with its head; the notice in its place when its read failed.
    parts: Option<(String, Result<Chart, Html>)>,
    /// How the question counts, a sentence each.
    how: Vec<Html>,
}

/// How old the numbers of a document are, and how to cite them.
struct Counted<'a> {
    complete: &'a Complete,
    citation: &'a Citation,
    /// The address of the document of the chart.
    document: String,
}

impl Counted<'_> {
    /// The last day in the numbers, days since 1970-01-01.
    fn last_day(&self) -> i64 {
        Date::parse_day(&self.citation.cut.as_of).map_or(0, Date::days)
    }

    /// The end of the last day in the numbers.
    fn as_of_ms(&self) -> i64 {
        (self.last_day() + 1) * DAY_MS
    }
}

/// The block of a question on the page of the methods: its parameters and its views.
#[derive(Template)]
#[template(
    source = r#"The parameters and the views: <a href="{{ href }}">how every question is counted</a>."#,
    ext = "html"
)]
struct Method {
    href: String,
}

/// A page to go on to.
struct Next {
    href: String,
    words: &'static str,
}

#[derive(Template)]
#[template(path = "question.html")]
struct QuestionPage<'a> {
    page: Page,
    /// The catalogue, where this serve has it.
    index: Option<String>,
    theme: &'static str,
    token: &'static str,
    title: Html,
    notices: Vec<Html>,
    answer: Html,
    choices: Html,
    path: &'static str,
    fields: Vec<Html>,
    /// The parameters that no field has.
    others: Vec<&'a (String, String)>,
    /// The request has a value that no choice has.
    is_open: bool,
    chart: Html,
    /// What the chart has no room for, and the page that shows it.
    earlier: Option<(Earlier, String)>,
    next: Option<String>,
    under: Option<Html>,
    parts: Option<(String, Html)>,
    related: Vec<Next>,
}

/// The page of `question`. `counted`: none while there is no number of it at all.
fn page(visit: &Visit, base: Page, question: Question<'_>, counted: Option<&Counted<'_>>) -> Html {
    let of = named(question.name);
    let context = visit.context();
    let asks = of.map_or(question.name, |of| of.asks);
    let theme = of.map_or(Theme::Size, |of| of.theme);
    let (token, theme) = words(theme);
    let asked_at = question.address.values("as_of").next();
    let now_ms = unix_ms(std::time::SystemTime::now());
    let mut notices = Vec::new();
    let mut facts = Vec::new();
    let mut how = question.how;
    let mut cited = None;
    if let Some(counted) = counted {
        let day = &counted.complete.complete_to;
        let cut = &counted.citation.cut;
        if asked_at.is_some() {
            let is_newest = cut.as_of == *day;
            facts.push(fmt::said(&format!(
                "as counted on {}{}",
                said(&cut.as_of),
                if is_newest {
                    ""
                } else {
                    ", not the newest numbers"
                }
            )));
        }
        notices.extend(counted.complete.rebuilding.as_ref().map(rebuilt));
        notices.extend(behind(day, now_ms));
        let line = format!(
            "The numbers are counted once a day, and complete to {}.",
            cut.as_of
        );
        how.insert(0, fmt::said(&line));
        // the insert day holds the periods of a request with no start too
        let with = [("as_of", &*cut.as_of)];
        let built = of.and_then(|of| of.built.as_ref());
        let is_kept = built.is_some_and(|built| built.question.per_insert_day());
        cited = Some(Cited {
            line: counted.citation.cite.clone(),
            link: is_kept.then(|| question.address.to(question.path, &["tables"], &with)),
        });
    }
    if let Some(built) = of.and_then(|of| of.built.as_ref())
        && context.to(METHODS, "").is_some()
    {
        how.push(Html::of(&Method {
            href: built.question.methods(),
        }));
    }
    notices.extend(question.notices);
    if !question.errors.is_empty() {
        notices.push(wrong(question.errors));
    }
    let goes_on = question.next.is_some();
    let cut = counted.map_or(i64::MAX, Counted::last_day);
    let chart = question.chart.map(|chart| chart.draw(cut, goes_on));
    let (chart, earlier) = chart.map_or((None, None), |(chart, earlier)| (Some(chart), earlier));
    let parts = question.parts;
    let of_parts = parts.iter().filter_map(|(_, chart)| chart.as_ref().ok());
    let charts = chart.iter().chain(of_parts);
    let page = Page {
        title: asks.to_owned(),
        place: Some(Place::Statistics),
        numbers: charts.map(|chart| chart.numbers.clone()).collect(),
        method: how,
        // the last part of the line is the command that repeats it, and a long one stands there alone
        cli: cited
            .as_ref()
            .and_then(Cited::command)
            .filter(|_| !over_time::is_long(question.address)),
        cited,
        share: Some(Share {
            path: question.path.to_owned(),
            description: of.map_or(String::new(), |of| of.meaning.to_owned()),
        }),
        ..base
    };
    let is_chosen = question
        .choices
        .groups
        .iter()
        .all(|(_, values)| values.iter().any(|choice| choice.is_here));
    Html::of(&QuestionPage {
        index: context.to(INDEX, ""),
        theme,
        token,
        title: Title {
            kind: asks.to_owned(),
            info: of.map(|of| {
                Info {
                    id: "question",
                    of: asks.to_owned(),
                    text: of.meaning.to_owned(),
                }
                .into()
            }),
            facts,
            ..Title::default()
        }
        .into(),
        notices,
        answer: question.answer.unwrap_or_default(),
        choices: question.choices.into(),
        path: question.path,
        others: {
            let is_field = |name: &str| question.fields.iter().any(|field| field.name == name);
            let own = question.address.0.iter();
            own.filter(|(name, _)| !is_field(name) && name != "cursor")
                .collect()
        },
        fields: question.fields.iter().map(Html::of).collect(),
        is_open: !is_chosen || asked_at.is_some() || !question.errors.is_empty(),
        chart: chart.map(|chart| chart.figure).unwrap_or_default(),
        earlier: earlier.map(|earlier| {
            let href = earlier.to(question.address, question.path);
            (earlier, href)
        }),
        next: question
            .next
            .map(|next| question.address.to(question.path, &[], &[("cursor", next)])),
        under: question.under,
        parts: parts.map(|(head, chart)| (head, chart.map_or_else(|notice| notice, |c| c.figure))),
        related: related(question.name)
            .iter()
            .filter_map(|next| next.of(context))
            .collect(),
        page,
    })
}

fn named(name: &str) -> Option<&'static StatsQuestion> {
    QUESTIONS.iter().find(|of| of.name == name)
}

/// The token of a theme and its name (docs/spec/web.md#stats-index).
fn words(theme: Theme) -> (&'static str, &'static str) {
    match theme {
        Theme::Size => ("size", "Size and growth"),
        Theme::Keys => ("keys", "Keys and authors"),
        Theme::Relays => ("relays", "Relays"),
        Theme::Spread => ("spread", "Spread and dependence"),
        Theme::Speed => ("speed", "Speed"),
        Theme::Removal => ("removal", "Removal and deletion"),
        Theme::Outbox => ("outbox", "The outbox model"),
        Theme::Protocol => ("protocol", "Protocol"),
        Theme::Money => ("money", "Money and graph"),
    }
}

/// A place that a question leads to.
enum Go {
    /// Another question, by its name.
    Question(&'static str),
    /// Another page, with the question that it answers.
    Page(&'static str, &'static str),
}

impl Go {
    /// The link, where this serve has the page.
    fn of(&self, context: &Context) -> Option<Next> {
        let (path, words) = match *self {
            Go::Question(name) => (
                format!("{INDEX}/{}", name.replace('_', "-")),
                named(name)?.asks,
            ),
            Go::Page(path, words) => (path.to_owned(), words),
        };
        let href = context.to(&path, "")?;
        Some(Next { href, words })
    }
}

/// Three pages that a reader of the question `name` goes on to.
fn related(name: &str) -> &'static [Go] {
    match name {
        "events" => &[
            Go::Question("authors"),
            Go::Page("/kinds", "Which kinds are in use?"),
            Go::Page("/coverage", "How much of the past was read?"),
        ],
        _ => &[],
    }
}

/// `8 December 2026`, from `2026-12-08`.
fn said(day: &str) -> String {
    Date::parse_day(day).map_or_else(|| day.to_owned(), |day| fmt::day_said(day.days()))
}

/// In place of the numbers of `of`: the word of what is missing, and why here.
async fn silent(visit: &Visit, of: &str, word: MissingWord) -> Result<Html, ReadError> {
    let here = visit.query().collection().await?;
    Ok(state::block(
        of,
        word,
        &missing::reason(word, Part::Record, &here),
    ))
}

/// A sentence for each value that the request has wrong.
fn wrong(errors: &[ProblemField]) -> Html {
    let line = |error: &ProblemField| match error.field.as_str() {
        "" => fmt::visible(&error.reason),
        field => format!("{}: {}", fmt::visible(field), fmt::visible(&error.reason)),
    };
    Notice {
        tone: Tone::Error,
        lead: "The question has a value that cannot be read".to_owned(),
        lines: errors.iter().map(|e| Html::text(&line(e))).collect(),
        ..Notice::default()
    }
    .into()
}

/// The numbers are those of the last good state of their table.
fn rebuilt(of: &Rebuilding) -> Html {
    Notice {
        lead: "The numbers are being counted again".to_owned(),
        lines: vec![fmt::said(&format!(
            "Since {} UTC. Until it ends, the page has the numbers of {}.",
            fmt::moment(of.since_ms, To::Minute),
            said(&of.good_as_of)
        ))],
        ..Notice::default()
    }
    .into()
}

/// The statistics stand still: the last day that they have, and how many days are missing (docs/spec/web.md#states).
pub(super) fn behind(complete_to: &str, now_ms: i64) -> Option<Html> {
    let last = Date::parse_day(complete_to)?.days();
    let due = now_ms.saturating_sub(LATE_MS).div_euclid(DAY_MS) - 1;
    let days = u64::try_from(due - last).ok().filter(|days| *days > 0)?;
    let days = match days {
        1 => "1 day".to_owned(),
        days => format!("{} days", fmt::count(days)),
    };
    let lead = format!(
        "Statistics are {days} behind: complete to {}",
        said(complete_to)
    );
    Some(
        Notice {
            tone: Tone::Warning,
            lead,
            ..Notice::default()
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the statistics are behind only when a day that had its time is missing: not in the first hours after its
    // end, and with the number of the missing days after them. Source of truth: docs/spec/web.md#states, "Statistics
    // behind"; the days by hand (2026-12-09 is day 20,796 since 1970).
    #[test]
    fn statistics_are_behind_after_their_time() {
        let of = |day: &str, hours: i64| {
            let now_ms = 20_796 * DAY_MS + hours * 3_600_000;
            behind(day, now_ms).map(|notice| notice.as_str().to_owned())
        };
        assert_eq!(of("2026-12-08", 23), None);
        // the day 2026-12-08 is not counted yet at 05:59, and late from 06:00 on
        assert_eq!(of("2026-12-07", 5), None);
        assert!(
            of("2026-12-07", 6)
                .unwrap()
                .contains("Statistics are 1 day behind")
        );
        let late = of("2026-12-05", 12).unwrap();
        assert!(late.contains("are 3 days behind: complete to 5 December 2026"));
        assert_eq!(of("no day", 12), None);
    }

    // Property: each question of the core has its theme in words, under the token that the core writes. Source of truth:
    // the table of docs/spec/web.md#stats-index.
    #[test]
    fn a_theme_has_the_words_of_the_table() {
        let table = include_str!("../../../../../docs/spec/web.md");
        for question in QUESTIONS {
            let (token, name) = words(question.theme);
            assert!(table.contains(&format!("| {name} | `{token}` |")), "{name}");
            let json = serde_json::to_value(question.theme).unwrap();
            assert_eq!(json, token);
        }
    }
}
