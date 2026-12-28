//! `/stats`: every question by its theme, with its answer now, from the one document `bigbrotr.stats/1`
//! (docs/spec/web.md#stats-index).

use std::collections::BTreeMap;

use askama::Template;
use bigbrotr_core::doc::{
    IndexItem, MissingWord, Now, Period, Question as Of, Reference, StatsIndexDoc, Theme, Unit,
    labels, questions_of_the_build,
};
use bigbrotr_core::time::Date;
use bigbrotr_core::{Level, unix_ms};
use bigbrotr_query::KindsAsk;
use bigbrotr_query::missing::{self, Part, Reason};
use bigbrotr_query::stats;

use super::count::signed;
use super::{INDEX, named, said, words};
use crate::http::Problem;
use crate::web::blocks::{Source, Title};
use crate::web::chart::{Axis, Frame, Plot, Series, Tables, Value, sparklines};
use crate::web::fmt;
use crate::web::head::{Context, Share, Visit};
use crate::web::home::{month_before, month_said};
use crate::web::html::Html;
use crate::web::page::{Page, Place};
use crate::web::state;

/// The themes, in the order of the page.
const THEMES: [Theme; 9] = [
    Theme::Size,
    Theme::Keys,
    Theme::Relays,
    Theme::Spread,
    Theme::Speed,
    Theme::Removal,
    Theme::Outbox,
    Theme::Protocol,
    Theme::Money,
];

/// Why the answer of a question by month is not there yet.
const OF_A_MONTH: &str = "the number of a whole month is counted after the end of the month";

/// A reason of so many rows stands once, over the table.
const SHARED: usize = 3;

const HOW: [&str; 2] = [
    "The answer now is that of the last month that has ended, as this installation counted it after its last closed day.",
    "The small line has the 13 newest months that have ended. A change is on the month before; it has no percent when the two \
     were read from different parts of the relays.",
];

/// Why the arrival spread has no row in the first days, also after the first count
/// (docs/spec/statistics.md#arrival-spread).
const FIRST_WEEK: &str =
    "an event has 7 days to arrive on other relays, so the first numbers come in the second week";

/// The pages of a theme that are no question of the list: their path and what they answer.
fn others(theme: Theme) -> &'static [(&'static str, &'static str, &'static str)] {
    match theme {
        Theme::Size => &[("/stats/summary", "", "How did the headline numbers change?")],
        Theme::Relays => &[("/map", "", "Where do the relays answer from?")],
        Theme::Outbox => &[(
            "/events",
            "?kinds=10002",
            "Which relays do authors declare?",
        )],
        Theme::Protocol => &[("/kinds", "", "Which kinds are in use?")],
        Theme::Money => &[("/rank", "", "Which keys do the seeds trust?")],
        Theme::Keys | Theme::Spread | Theme::Speed | Theme::Removal => &[],
    }
}

/// One question of the page.
struct Row {
    asks: String,
    href: Option<String>,
    /// The answer now, or the word in its place.
    now: Html,
    /// Why there is none, where the page does not say it over the table.
    why: Option<String>,
    /// Where the answer of a question with no page is.
    elsewhere: Option<Html>,
    /// The small line of its newest months.
    line: Option<Html>,
    change: Html,
    /// Its own last day, where it is behind the others.
    complete: Option<String>,
}

struct Group {
    token: &'static str,
    name: &'static str,
    rows: Vec<Row>,
}

#[derive(Template)]
#[template(path = "stats.html")]
struct Index {
    page: Page,
    title: Html,
    notice: Option<Html>,
    /// Each word that stands in many rows, and why.
    reasons: Vec<(Html, String)>,
    groups: Vec<Group>,
}

impl Index {
    /// `22 questions in 9 themes`.
    fn count(&self) -> Html {
        let of = |n: usize, one| {
            let n = u64::try_from(n).unwrap_or(u64::MAX);
            format!("{} {}", fmt::count(n), fmt::things(n, one))
        };
        let questions = self.groups.iter().map(|group| group.rows.len()).sum();
        fmt::said(&format!(
            "{} in {}",
            of(questions, "question"),
            of(self.groups.len(), "theme")
        ))
    }
}

/// Why a question has no number.
struct Silent {
    label: &'static str,
    /// None where the notice of the page says it.
    why: Option<String>,
}

/// Where the answer of a question with no page is.
#[derive(Template)]
#[template(
    source = r#"no page yet: read it {% if let Some(document) = document %}as <a href="{{ document }}">JSON</a>, or {% endif %}in a terminal with <code>bigbrotr stats {{ question }}</code>"#,
    ext = "html"
)]
struct Elsewhere<'a> {
    /// None where this serve has no answer of it.
    document: Option<String>,
    question: &'a str,
}

pub(in crate::web) async fn index(visit: Visit, tables: Tables) -> Result<Html, Problem> {
    let doc = stats::index(visit.query(), visit.budget()).await?;
    let mut silent: BTreeMap<&str, Silent> = BTreeMap::new();
    if !doc.missing.0.is_empty() {
        let here = visit.query().collection().await?;
        for (path, word) in &doc.missing.0 {
            // `events` or `events.now`
            let question = path.split('.').next().unwrap_or(path);
            let part = if [Of::RelayReach, Of::RelayCensus]
                .map(Of::word)
                .contains(&question)
            {
                Part::Census
            } else {
                Part::Record
            };
            let at_meta = (*word == MissingWord::NotMeasured).then(|| at_meta(&visit, question));
            let own = doc.items.iter().find(|item| item.question == question);
            let is_of_week = own.is_some_and(|item| item.first_day.is_some());
            let why = match at_meta.flatten() {
                Some(kinds) => format!("{kinds} at the level meta, without the tags that it needs"),
                None if is_of_week => FIRST_WEEK.to_owned(),
                None if *word == MissingWord::NotYet && is_of_months(question) => {
                    OF_A_MONTH.to_owned()
                }
                None => missing::reason(*word, part, &here).text,
            };
            let is_next = why == missing::FIRST_COUNT;
            // the label says "after the next count"
            let label = if *word == MissingWord::NotYet && !is_next {
                "not yet"
            } else {
                word.label()
            };
            // the notice has the hour of the first count
            let why = (!is_next || doc.first_count.is_none()).then_some(why);
            silent.insert(question, Silent { label, why });
        }
    }
    // the document has the requests, which are counted without their tags
    let deletions = Of::Deletions.word();
    if let Some(kinds) = at_meta(&visit, deletions) {
        silent.entry(deletions).or_insert_with(|| Silent {
            label: MissingWord::NotMeasured.label(),
            why: Some(format!(
                "{kinds} at the level meta, without the tags that name what to delete"
            )),
        });
    }
    let base = Page {
        tables,
        ..visit.page("Statistics")
    };
    Ok(page(visit.context(), base, &doc, &silent))
}

/// Whether the answer of `question`, or each item of it, is of a whole month. The arrival spread has its month while it
/// runs, from the first week on.
fn is_of_months(question: &str) -> bool {
    if question == Of::ArrivalSpread.word() {
        return false;
    }
    let built = named(&question.replace('-', "_")).and_then(|of| of.built.as_ref());
    built.is_some_and(|built| built.headline.is_some() || built.periods == [Period::Month])
}

/// The kinds that `question` reads and that are stored without their tags.
fn at_meta(visit: &Visit, question: &str) -> Option<String> {
    let needs: &[u16] = match question {
        "deletions" | "deletion-compliance" => &[5, 62],
        "zaps" => Reference::Zap.kinds(),
        "cited" => Reference::Any.kinds(),
        _ => return None,
    };
    let ask = KindsAsk {
        kinds: needs.to_vec(),
        ..KindsAsk::default()
    };
    let now_ms = unix_ms(std::time::SystemTime::now());
    let doc = visit.query().kinds(&ask, now_ms).ok()?;
    let low = doc.items.iter().filter(|item| item.level == Level::Meta);
    let low: Vec<String> = low.map(|item| item.kind_min.to_string()).collect();
    match low.as_slice() {
        [] => None,
        [one] => Some(format!("kind {one} is stored")),
        many => Some(format!("kinds {} are stored", many.join(", "))),
    }
}

/// The number of a question with the label of its field, and its month.
fn answer(item: &IndexItem, now: &Now) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<b>{{ value }}</b> {{ label }}, {{ month }}{% if is_low %}, low coverage{% endif %}"#,
        ext = "html"
    )]
    struct Answer {
        value: Html,
        label: String,
        month: Html,
        is_low: bool,
    }
    // the name of the document in the list of the core
    let document = format!("stats.{}", item.question.replace('-', "_"));
    let label = labels(&document).get(&format!("items[].{}", now.field));
    let label = label.map_or_else(|| now.field.clone(), |label| label.to_lowercase());
    Html::of(&Answer {
        value: number(now.unit, now.value.0),
        label,
        month: fmt::said(&month_said(now.start.get(..7).unwrap_or(&now.start))),
        is_low: now.low_coverage == Some(true),
    })
}

/// A value of the log in the form of its unit.
pub(super) fn number(unit: Unit, value: f64) -> Html {
    match unit {
        Unit::Share => fmt::share(value),
        Unit::Bytes => fmt::bytes(fmt::whole(value)),
        Unit::Events | Unit::EventsOnRelays | Unit::Authors | Unit::Keys | Unit::Relays => {
            fmt::number(fmt::whole(value))
        }
    }
}

/// A name in the head of a list of numbers of many units, with its own: "Notes on one relay only (%)".
pub(super) fn with_unit(name: &str, unit: Unit) -> String {
    let unit = match unit {
        Unit::Share => "%",
        Unit::Bytes => "bytes",
        Unit::Events | Unit::EventsOnRelays => "events",
        Unit::Authors | Unit::Keys => "keys",
        Unit::Relays => "relays",
    };
    format!("{name} ({unit})")
}

fn first_of(now: &Now) -> Option<i64> {
    Some(Date::parse_day(&now.start)?.days())
}

fn page(
    context: &Context,
    base: Page,
    doc: &StatsIndexDoc,
    silent: &BTreeMap<&str, Silent>,
) -> Html {
    let complete_to = doc
        .items
        .iter()
        .filter_map(|item| item.complete_to.as_deref())
        .max();
    // the small lines end with the newest month of all of them
    let with_line: Vec<(&IndexItem, &Now, i64)> = doc
        .items
        .iter()
        .filter_map(|item| {
            let now = item.now.as_ref()?;
            Some((item, now, first_of(now)?))
        })
        .collect();
    let newest = with_line
        .iter()
        .map(|(.., at)| *at)
        .max()
        .unwrap_or_default();
    let months_to = |at: i64| {
        (0..)
            .take_while(|back| month_before(newest, *back) > at)
            .count()
    };
    let longest = with_line
        .iter()
        .map(|(_, now, at)| now.series.len() + months_to(*at));
    let n = longest.max().unwrap_or(0);
    let names: Vec<String> = with_line
        .iter()
        .map(|(item, now, _)| with_unit(&item.asks, now.unit))
        .collect();
    let series: Vec<Series<'_>> = with_line
        .iter()
        .zip(&names)
        .map(|((_, now, at), name)| {
            let after = months_to(*at);
            let before = n.saturating_sub(now.series.len() + after);
            let own = now.series.iter().enumerate().map(|(k, value)| {
                let is_last = k + 1 == now.series.len();
                let share = now.unit == Unit::Share;
                let value = value.map(|v| if share { v.0 * 100.0 } else { v.0 });
                match value {
                    None => Value::None("not shown"),
                    Some(v) if is_last && now.low_coverage == Some(true) => Value::Low(v),
                    Some(v) => Value::Whole(v),
                }
            });
            let values = std::iter::repeat_n(Value::None("not shown"), before)
                .chain(own)
                .chain(std::iter::repeat_n(Value::None("not counted yet"), after));
            Series {
                name,
                values: values.collect(),
            }
        })
        .collect();
    let back = i64::try_from(n.saturating_sub(1)).unwrap_or_default();
    let (year, month, _) = fmt::civil(month_before(newest, back));
    let frame = Frame {
        id: "months",
        what: "The answer of each question by month",
        is_narrow: true,
    };
    let plot = Plot {
        x: Axis::Months { year, month },
        period: "Month",
        unit: "",
    };
    let lines = sparklines(&frame, &plot, &series);
    let line_of = |item: &IndexItem| {
        let at = with_line
            .iter()
            .position(|(of, ..)| of.question == item.question);
        at.and_then(|at| lines.lines.get(at)).cloned()
    };

    let reason_of = |item: &IndexItem| {
        let silent = silent.get(&*item.question);
        let silent = silent.filter(|_| item.now.is_none())?;
        Some((silent.label, silent.why.as_deref()?))
    };
    let mut reasons: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for reason in doc.items.iter().filter_map(reason_of) {
        *reasons.entry(reason).or_default() += 1;
    }
    reasons.retain(|_, rows| *rows >= SHARED);

    let row = |item: &IndexItem| {
        let path = format!("{INDEX}/{}", item.question);
        let href = if item.links.self_.is_some() {
            context.to(&path, "")
        } else {
            // it is a question about one relay: the list leads to each of them
            context.to("/relays", "")
        };
        let silent = silent.get(&*item.question);
        let change = item.now.as_ref().and_then(|now| {
            let (_, month, _) = fmt::civil(month_before(first_of(now)?, 1));
            // the change of a share would read as points
            let share = (now.unit == Unit::Share).then(|| now.series.iter().rev().nth(1));
            let share = share.flatten().copied().flatten();
            Some(match now.coverage_changed {
                Some(true) => Html::text("read from other relays"),
                _ if let Some(before) = share => fmt::said(&format!(
                    "{}: {} %",
                    fmt::month_name(month),
                    fmt::percent(before.0)?
                )),
                _ => fmt::said(&format!(
                    "{} on {}",
                    signed(now.change?),
                    fmt::month_name(month)
                )),
            })
        });
        // the number stands for its last two ended months, and neither has an event
        let is_counted = named(&item.question.replace('-', "_"))
            .and_then(|of| of.built.as_ref()?.headline)
            .is_some();
        let nowhere = if is_counted {
            "none in the last two months: see its page"
        } else if item.links.self_.is_none() {
            "no single number: see the page of each relay"
        } else if href.is_some() {
            "no single number: see its page"
        } else {
            "no single number"
        };
        let elsewhere = href.is_none().then(|| {
            let document = item.links.self_.clone().filter(|_| silent.is_none());
            Html::of(&Elsewhere {
                document: document.and_then(|document| context.json(document)),
                question: &item.question,
            })
        });
        Row {
            asks: item.asks.clone(),
            href,
            elsewhere,
            now: match (&item.now, silent) {
                (Some(now), _) => answer(item, now),
                (None, Some(silent)) => state::unknown(silent.label),
                (None, None) => Html::text(nowhere),
            },
            why: reason_of(item)
                .filter(|reason| !reasons.contains_key(reason))
                .map(|(_, why)| why.to_owned()),
            line: line_of(item),
            change: change.unwrap_or_default(),
            complete: item
                .complete_to
                .as_ref()
                .filter(|day| Some(day.as_str()) < complete_to)
                .map(|day| said(day)),
        }
    };
    let groups = THEMES.into_iter().map(|theme| {
        let (token, name) = words(theme);
        let own = doc.items.iter().filter(|item| item.theme == theme).map(row);
        let others = others(theme).iter().filter_map(|(path, rest, asks)| {
            Some(Row {
                asks: (*asks).to_owned(),
                href: Some(context.to(path, rest)?),
                now: Html::default(),
                why: None,
                elsewhere: None,
                line: None,
                change: Html::default(),
                complete: None,
            })
        });
        Group {
            token,
            name,
            rows: own.chain(others).collect(),
        }
    });
    let groups: Vec<Group> = groups.filter(|group| !group.rows.is_empty()).collect();
    let as_of_ms = complete_to
        .and_then(Date::parse_day)
        .map(|day| (day.days() + 1) * fmt::DAY_MS);
    let notice = doc.first_count.as_ref().map(|first| {
        let (text, fix) = (first.when(), None);
        state::block("The statistics", MissingWord::NotYet, &Reason { text, fix })
    });
    let facts = complete_to.map(|day| fmt::said(&format!("complete to {}", said(day))));
    Html::of(&Index {
        title: Title {
            kind: "Statistics".to_owned(),
            facts: facts.into_iter().collect(),
            ..Title::default()
        }
        .into(),
        notice,
        reasons: reasons
            .keys()
            .map(|(label, why)| (state::unknown(label), (*why).to_owned()))
            .collect(),
        groups,
        page: Page {
            place: Some(Place::Statistics),
            as_of_ms,
            // before the first number there is no month to list
            numbers: (n > 0).then_some(lines.numbers).into_iter().collect(),
            method: HOW.map(fmt::said).into(),
            sources: vec![Source {
                json: context.json("/v1/stats".to_owned()),
                ..Source::new(&["bb.headline_log"], as_of_ms.unwrap_or_default())
            }],
            cli: Some("bigbrotr stats".to_owned()),
            share: Some(Share {
                path: INDEX.to_owned(),
                description: format!(
                    "{} questions about Nostr, each with the answer of one installation.",
                    questions_of_the_build().count()
                ),
            }),
            ..base
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: each theme has a group on the page, in the order of the specification, so no way to it leads nowhere.
    // Source of truth: the table of docs/spec/web.md#stats-index.
    #[test]
    fn every_theme_has_its_place() {
        let spec = include_str!("../../../../../docs/spec/web.md");
        let mut from = 0;
        for theme in THEMES {
            let (token, name) = words(theme);
            let row = format!("| {name} | `{token}` |");
            let at = spec[from..].find(&row);
            from += at.unwrap_or_else(|| panic!("{row}, after {from}"));
        }
    }

    // Property: a question whose page this serve does not have is no plain text: its row has the command of its answer.
    // Source of truth: the golden document of docs/spec/api.md#res-stats-index, and a serve with no page.
    #[test]
    fn a_question_with_no_page_says_where_its_answer_is() {
        let doc = include_str!("../../../../core/tests/golden/stats-1.json");
        let doc: StatsIndexDoc = serde_json::from_str(doc).unwrap();
        let nowhere = Context::default();
        let page = page(&nowhere, Page::default(), &doc, &BTreeMap::new());
        for item in &doc.items {
            let command = format!(
                "no page yet: read it in a terminal with <code>bigbrotr stats {}</code>",
                item.question
            );
            assert!(page.as_str().contains(&command), "{command}: {page}");
        }
    }
}
