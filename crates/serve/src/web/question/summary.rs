//! `/stats/summary`: the headline numbers of each month, as they were shown first and as they were shown last
//! (`bigbrotr.stats.summary/1`, docs/spec/web.md#stats-summary).

use askama::Template;
use bigbrotr_core::doc::{
    Grain, Headline, Period, Question as Of, SUMMARY_ASKS, StatsSummaryDoc, SummaryItem, Theme,
};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, Range, SummaryAsk, insert_day};

use super::index::{number, with_unit};
use super::over_time::{Earlier, NEWEST};
use super::own::Own;
use super::{Asks, Block, Body, Counted, Question, Words, is_low_number};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{Choices, Source};
use crate::web::chart::{Axis, Frame, Plot, Series, Value, sparklines};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_before};
use crate::web::html::Html;
use crate::web::state;

const HOW: [&str; 4] = [
    "After each closed day this installation writes its headline numbers into a log, which is never counted again. So a \
     number that somebody read here can be read again later.",
    "First: the first value that was shown for the month, at the end of it. Last: the newest one that was shown for it. The \
     log follows a month for about two months; the link of a month leads to its number of today.",
    "The two differ by what arrived between them, mostly events that history brought.",
    "Low coverage: fewer than 0.8 of the collected relays gave the month, by their number or weighted by their events.",
];

/// The headlines that have a value for each month, with their words.
const MONTHLY: [(Headline, &str); 10] = [
    (Headline::EventsMonth, "Events seen"),
    (Headline::AuthorsMonth, "Keys that signed an event"),
    (Headline::AuthorsNewMonth, "Keys seen for the first time"),
    (
        Headline::AuthorsTwoDaysMonth,
        "Keys that signed on two days or more",
    ),
    (Headline::AuthorsNoteMonth, "Keys that published a note"),
    (Headline::RelaysMonth, "Relays with an event of the month"),
    (Headline::RelaysHalf, "Relays that hold half of the events"),
    (Headline::Relays90, "Relays that hold 90 % of the events"),
    (Headline::OneRelayShare, "Notes on one relay only"),
    (Headline::RelaysP50, "Relays of the median note"),
];

pub(super) struct Summary {
    own: Own,
    ask: SummaryAsk,
}

/// One headline: its small line, and a cell for each month.
struct Row {
    words: &'static str,
    line: Html,
    cells: Vec<Option<Month>>,
    /// In place of the cells where every one is none: why this installation has no such number, or that the log has none.
    silent: Html,
}

struct Month {
    last: Shown,
    /// Where it is another value than the last one.
    first: Option<Shown>,
    /// The page that has the number of today.
    href: Option<String>,
    is_low: bool,
}

struct Shown {
    value: Html,
    /// The insert day of its cut: `9 Dec`.
    day: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="scroll-x" tabindex="0" role="region" aria-label="The headline numbers of each month"><table class="tbl dense hl"><thead><tr><th>Number</th>{% for month in months %}<th class="num">{{ month }}</th>{% endfor %}</tr></thead><tbody>
{%- for row in rows -%}
<tr><td class="w">{{ row.words }}{% if !row.cells.iter().all(Option::is_none) %}<br>{{ row.line }}{% endif %}</td>
{%- if row.cells.iter().all(Option::is_none) -%}
<td class="w" colspan="{{ row.cells.len() }}">{{ row.silent }}</td>
{%- else -%}
{%- for cell in row.cells -%}
<td class="num">{% if let Some(m) = cell %}{% if let Some(href) = m.href %}<a href="{{ href }}">{{ m.last.value }}</a>{% else %}{{ m.last.value }}{% endif %}<span class="under">{% if m.first.is_none() %}first and last, {% endif %}{{ m.last.day }}</span>{% if let Some(first) = m.first %}<span class="under">first {{ first.value }}, {{ first.day }}</span>{% endif %}{% if m.is_low %}<span class="under">low coverage</span>{% endif %}{% else %}{{ silent }}{% endif %}</td>
{%- endfor -%}
{%- endif -%}
</tr>
{%- endfor -%}
</tbody></table></div>"#,
    ext = "html"
)]
struct Numbers {
    /// The newest first, which stays in sight in a narrow box.
    months: Vec<Html>,
    /// In place of a month that the log, or this page of it, does not have.
    silent: Html,
    rows: Vec<Row>,
}

pub(super) struct Read {
    doc: StatsSummaryDoc,
    /// The first day of the document and its range, where the request begins before them.
    newest: Option<(i64, Range)>,
}

impl Asks for Summary {
    const NAME: &'static str = "summary";
    const PATH: &'static str = "/stats/summary";
    const NUMBERS: &'static str = "The headline numbers";
    const GO_ON: [Go; 3] = [
        Go::Question("events"),
        Go::Question("authors"),
        Go::Question("replication"),
    ];
    type Read = Read;

    fn words() -> Words {
        Words {
            asks: SUMMARY_ASKS,
            theme: Theme::Published,
            meaning: "The headline numbers as this installation showed them: for each month the first and the last value that \
                      its log holds, each with the day of its count.",
            question: Some(Of::Summary),
        }
    }

    fn of(own: Own, p: &mut Params) -> Summary {
        let names: Vec<Headline> = p.list("name", params::word);
        if names.iter().any(|name| name.grain() != Grain::Month) {
            p.refuse(
                "name",
                "not a number of a month: the document of the API has each one",
            );
        }
        let ask = SummaryAsk {
            names,
            range: range(p),
            as_of: p.one("as_of", insert_day),
        };
        Summary { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let range = self.ask.range;
        let counted_to = visit.query().counted_to(visit.budget()).await?;
        let of = (Period::Month, NEWEST);
        let newest = self.own.newest_periods(range, of, counted_to);
        let ask = SummaryAsk {
            names: self.names(),
            range: newest.as_ref().map_or(range, |(_, range)| *range),
            ..self.ask.clone()
        };
        let paging = self.own.paging(all().limit);
        let doc = stats::summary(visit.query(), &ask, paging, visit.budget()).await?;
        Ok(Read { doc, newest })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
        fields.push(own.field("name", "Only the numbers", "events_month, authors_month"));
        Question {
            choices: Choices {
                groups: vec![("Period", own.spans(Period::Month))],
            },
            fields,
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let Read { doc, newest } = read;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let limit = self.own.limit(all().limit).to_string();
        let names: Vec<&str> = self.names().iter().map(|name| name.as_str()).collect();
        let names = names.join(",");
        let first = newest
            .as_ref()
            .map(|(first, _)| super::own::month_of(*first));
        let first = first.as_deref().map(|first| ("since", first));
        let with = [("name", &*names), ("limit", &*limit)];
        let with: Vec<(&str, &str)> = with.into_iter().chain(first).collect();
        let document = self.own.document(&[], &with);
        let (table, numbers) = self.table(context, doc);
        // with a value in the first month that has room there can be others before it
        let earlier = newest
            .as_ref()
            .map(|(first, _)| *first)
            .filter(|first| doc.items.iter().filter_map(month_of).any(|of| of == *first));
        let earlier = earlier.map(|first| Earlier {
            most: format!("{NEWEST} months"),
            first: None,
            until: super::own::month_of(first - 1),
            from: Some(super::own::month_of(first)),
        });
        let is_empty = doc.items.is_empty();
        // one word for the page only where each of its numbers has it, and it is of no month that will come
        let of = |name: Headline| state::word(name.as_str(), &doc.missing);
        let mut words = self.names().into_iter().map(of);
        let word = words.next().flatten();
        let word = word.filter(|word| is_empty && !word.is_to_come());
        let silent = word.filter(|word| words.all(|of| of == Some(*word)));
        let question = Question {
            silent,
            // of a month that will come, and of one before the first count, which will not
            nothing: (is_empty && silent.is_none()).then(|| {
                let why = "The log has a month from its end on, and none of a time before this installation began to count.";
                ("No headline number of this time".to_owned(), why.to_owned())
            }),
            how: HOW.map(fmt::said).into(),
            next: doc
                .page
                .next
                .as_deref()
                .map(|next| self.own.to(&[], &[("cursor", next)])),
            numbers: numbers.into_iter().collect(),
            parts: vec![Block {
                id: "months",
                head: "Each month, the newest first, as it was shown last and first".to_owned(),
                body: Body::Html(table),
                is_wide: true,
            }],
            earlier,
            sources: vec![
                Source::new(&["bb.headline_log"], counted.as_of_ms())
                    .of_list(context.json(document)),
            ],
            ..self.question()
        };
        (question, counted)
    }
}

fn month_of(item: &SummaryItem) -> Option<i64> {
    Some(Date::parse_day(item.start.as_deref()?)?.days())
}

impl Summary {
    /// Those of the request, else every one that has a value for each month.
    fn names(&self) -> Vec<Headline> {
        if self.ask.names.is_empty() {
            MONTHLY.map(|(name, _)| name).into()
        } else {
            self.ask.names.clone()
        }
    }

    /// The table of the page, and the numbers of its small lines.
    fn table(&self, context: &Context, doc: &StatsSummaryDoc) -> (Html, Option<Html>) {
        let starts = || doc.items.iter().filter_map(month_of);
        let Some((first, last)) = starts().min().zip(starts().max()) else {
            let words = "The log has no month of this time.";
            return (Html::text(words), None);
        };
        let mut months: Vec<i64> = (0..)
            .map(|back| month_before(last, back))
            .take_while(|month| *month >= first)
            .collect();
        months.reverse();
        let names = self.names();
        let silent = match doc.page.next {
            Some(_) => Html::text("on a later page"),
            None => state::unknown("not in the log"),
        };
        let why = |name: &Headline| {
            let word = state::word(name.as_str(), &doc.missing);
            let word = word.filter(|word| doc.page.next.is_none() && !word.is_to_come());
            word.map_or_else(|| silent.clone(), |word| state::unknown(word.label()))
        };
        let of: Vec<(&str, Html, Vec<Option<&SummaryItem>>)> = MONTHLY
            .iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(name, words)| {
                let own = || doc.items.iter().filter(|item| item.name == *name);
                let item = |month: &i64| own().find(|item| month_of(item) == Some(*month));
                (*words, why(name), months.iter().map(item).collect())
            })
            .collect();
        let heads: Vec<String> = MONTHLY
            .iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(name, words)| with_unit(words, name.unit()))
            .collect();
        let series: Vec<Series<'_>> = of
            .iter()
            .zip(&heads)
            .map(|((.., items), name)| Series {
                name,
                values: items.iter().map(|item| value(*item)).collect(),
            })
            .collect();
        let (year, month, _) = fmt::civil(first);
        let frame = Frame {
            id: "headlines",
            what: "The headline numbers by month",
            is_narrow: true,
        };
        let plot = Plot {
            x: Axis::Months { year, month },
            period: "Month",
            unit: "",
        };
        let lines = sparklines(&frame, &plot, &series);
        let rows = of
            .into_iter()
            .zip(lines.lines)
            .map(|((words, silent, items), line)| Row {
                words: MONTHLY
                    .iter()
                    .map(|(_, of)| *of)
                    .find(|of| *of == words)
                    .unwrap_or_default(),
                line,
                cells: items
                    .into_iter()
                    .rev()
                    .map(|item| Some(shown(context, item?)))
                    .collect(),
                silent,
            });
        let table = Numbers {
            months: months
                .iter()
                .rev()
                .map(|month| {
                    let (year, month, _) = fmt::civil(*month);
                    fmt::said(&fmt::month_said(year, month))
                })
                .collect(),
            silent: silent.clone(),
            rows: rows.collect(),
        };
        (Html::of(&table), Some(lines.numbers))
    }
}

/// A value of the log as a chart draws it.
fn value(item: Option<&SummaryItem>) -> Value {
    let Some(item) = item else {
        return Value::None("not shown");
    };
    let last = item.last.value.0;
    let last = if item.unit == bigbrotr_core::doc::Unit::Share {
        last * 100.0
    } else {
        last
    };
    if is_low_number(item) {
        Value::Low(last)
    } else {
        Value::Whole(last)
    }
}

fn shown(context: &Context, item: &SummaryItem) -> Month {
    let of = |shown: &bigbrotr_core::doc::Shown| Shown {
        value: number(item.unit, shown.value.0),
        day: Date::parse_day(&shown.as_of)
            .map_or(shown.as_of.clone(), |day| fmt::day_short(day.days())),
    };
    let href = item.links.now.as_deref().and_then(|now| {
        let page = now.strip_prefix("/v1")?;
        let (path, query) = page.split_once('?').unwrap_or((page, ""));
        context.to(path, &format!("?{query}"))
    });
    Month {
        first: (item.first != item.last).then(|| of(&item.first)),
        last: of(&item.last),
        href,
        is_low: is_low_number(item),
    }
}
