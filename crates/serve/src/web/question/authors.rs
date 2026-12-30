//! `/stats/authors`: how many keys signed an event, by day, week or month (`bigbrotr.stats.authors/1`). Each period is a
//! count of its own: a month is not the sum of its days.

use bigbrotr_core::doc::{AuthorsDoc, AuthorsPerPeriod, AuthorsThen, Compare, MissingWord, Period};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, AuthorsAsk, insert_day};

use super::count::{
    AnswerMonth, Denominator, Said, Then, against, heads, reading, then_drawn, then_name, then_said,
};
use super::newest::{Newest, Room, newest};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::{Own, month_of, whole_of, word};
use super::periods::{Periods, Point, State, months_failed};
use super::{Answered, Asks, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{ANSWER, CHART, Choices, Source};
use crate::web::chart::Value;
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::all;
use crate::web::html::Html;
use crate::web::state;

const HOW: [&str; 5] = [
    "A key counts once in a period when an event of it has its date in that period. The date is the one that the author wrote \
     in the event (created_at).",
    "The day, the week and the month are three counts, each exact. A month is not the sum of its days: a key that signed on \
     ten days counts once in the month. A week starts on Monday, UTC.",
    "A key is not a person: one person can hold many, and a program signs too.",
    "The one-time keys are counted apart. A group message (kind 445) and a gift wrap (kind 1059) are signed by a fresh key \
     each, so a key with no other event is no author.",
    "Low coverage: fewer than 0.8 of the collected relays gave the month, by their number or weighted by their events.",
];

pub(super) struct Authors {
    own: Own,
    ask: AuthorsAsk,
}

pub(super) struct Read {
    over_time: AuthorsDoc,
    /// The periods that have no room on the page.
    earlier: Option<Earlier>,
    /// The month of the answer, against another one.
    month: Option<(String, Result<AuthorsDoc, ReadError>)>,
}

impl Asks for Authors {
    const NAME: &'static str = "authors";
    const PATH: &'static str = "/stats/authors";
    const NUMBERS: &'static str = "The keys that signed an event";
    const GO_ON: [Go; 3] = [
        Go::Question("author_volume"),
        Go::Question("events"),
        Go::Question("cited"),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Authors {
        let ask = AuthorsAsk {
            range: range(p),
            period: p.one("period", params::word),
            compare: p.one("compare", params::word),
            as_of: p.one("as_of", insert_day),
        };
        Authors { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(MOST_DAYS);
        let read = |range| {
            let ask = AuthorsAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::authors(q, &ask, paging, budget).await }
        };
        let room = Room {
            period: self.period(),
            rows: 1,
            page: MOST_DAYS,
        };
        let Newest {
            doc: over_time,
            earlier,
        } = newest(&self.own, self.ask.range, room, read).await?;
        let as_of = &over_time.citation.cut.as_of;
        let ask = AuthorsAsk {
            period: Some(Period::Month),
            compare: None,
            ..self.ask.clone()
        };
        let whole = whole_of(&over_time, stats::authors(q, &ask, all(), budget)).await?;
        let counted = |doc: &AuthorsDoc| {
            let items = doc.items.iter().flatten();
            items
                .filter_map(|item| self.month(&item.start, as_of))
                .collect()
        };
        let docs = (&over_time, whole.as_ref());
        let month = match self.own.month_of_answer(as_of, docs, counted) {
            Some((month, range)) => {
                let ask = AuthorsAsk {
                    range,
                    period: Some(Period::Month),
                    compare: self.ask.compare.or(Some(Compare::Previous)),
                    as_of: None,
                };
                Some((month, stats::authors(q, &ask, all(), budget).await))
            }
            None => None,
        };
        Ok(Read {
            over_time,
            earlier,
            month,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let by = [
            ("by day", Period::Day),
            ("by week", Period::Week),
            ("by month", Period::Month),
        ];
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(self.period())),
                    ("One column", own.by(&by, self.period(), Period::Day)),
                    ("The numbers", own.compared()),
                ],
            },
            fields: own.time_fields(false),
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.over_time;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let periods = self.periods(doc);
        let span = self.own.span(&doc.range, self.period());
        let items = || doc.items.iter().flatten();
        let points: Vec<Point> = items()
            .filter_map(|item| periods.point(&item.start, item.authors))
            .collect();
        let mut question = Question {
            answer: self.answer(&points, read.month.as_ref()),
            nothing: Some(periods.nothing(
                "No key that signed an event".to_owned(),
                &self.own,
                None,
                span,
            )),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question()
        };
        if question.silent.is_none() {
            let next = doc.page.next.as_deref();
            let next = next.map(|next| self.own.to(&[], &[("cursor", next)]));
            question.draw(self.over_time(doc, &points), &counted, next);
        }
        if let Some((month, Ok(total))) = &read.month {
            let has_number = total.items.iter().flatten().next().is_some();
            let line = Denominator::of(&total.coverage, month, has_number);
            question.under.extend(line.map(|line| line.line(context)));
        }
        question.under.extend(one_time(doc));
        (question, counted)
    }
}

impl Authors {
    fn period(&self) -> Period {
        self.ask.period.unwrap_or(Period::Day)
    }

    /// The month of the last day of the period that starts on `start`, up to the insert day `as_of`: its keys can have
    /// signed on that day alone.
    fn month(&self, start: &str, as_of: &str) -> Option<String> {
        let [start, end] = [start, as_of].map(|day| Date::parse_day(day).map(Date::days));
        let last = match self.period() {
            Period::Week => (start? + 6).min(end?),
            Period::Day | Period::Month => start?,
        };
        Some(month_of(last))
    }

    fn periods<'a>(&self, doc: &'a AuthorsDoc) -> Periods<'a> {
        Periods {
            period: self.period(),
            as_of: &doc.citation.cut.as_of,
            coverage: Some(&doc.coverage),
            failed: months_failed(&doc.complete),
            is_after_end: false,
            skipped: &[],
            left_out: &[],
            none: "no key seen",
        }
    }

    /// By month the keys with an event on two days or more have a line beside all of them: many keys of a month never write
    /// again.
    fn over_time<'a>(&self, doc: &'a AuthorsDoc, points: &[Point]) -> OverTime<'a> {
        let items = || doc.items.iter().flatten();
        let cells = |item: &AuthorsPerPeriod| {
            let authors = |then: &AuthorsThen| fmt::count(then.authors);
            let cells = against(item.against.as_ref(), authors);
            Some((Date::parse_day(&item.start)?.days(), cells))
        };
        let then = |item: &AuthorsPerPeriod| {
            let authors = |then: &AuthorsThen| fmt::float(then.authors);
            let then = then_drawn(item.against.as_ref(), authors)?;
            Some((Date::parse_day(&item.start)?.days(), then))
        };
        let mut lines = vec![Line {
            values: points.iter().map(Point::drawn).collect(),
            beside: items().filter_map(cells).collect(),
            then: items().filter_map(then).collect(),
            ..Line::default()
        }];
        let has_two_days = items().any(|item| item.two_days.is_some());
        if has_two_days && self.ask.compare.is_none() {
            let of = |(point, item): (&Point, &AuthorsPerPeriod)| {
                let value = item.two_days.map(|n| point.state.drawn(fmt::float(n)));
                (
                    point.start,
                    value.unwrap_or(Value::None(MissingWord::NotYet.label())),
                )
            };
            if let [all] = lines.as_mut_slice() {
                "signed an event".clone_into(&mut all.name);
            }
            lines.push(Line {
                name: "on two days or more".to_owned(),
                values: points.iter().zip(items()).map(of).collect(),
                ..Line::default()
            });
        }
        OverTime {
            periods: self.periods(doc),
            what: "Keys that signed an event",
            unit: "keys",
            span: self.own.span(&doc.range, self.period()),
            most_days: MOST_DAYS,
            lines,
            is_one_whole: true,
            against: self.ask.compare.map(then_name),
            heads: heads(self.ask.compare),
        }
    }

    fn answer(
        &self,
        points: &[Point],
        month: Option<&(String, Result<AuthorsDoc, ReadError>)>,
    ) -> Option<Answered> {
        let total = month.and_then(|(_, total)| total.as_ref().ok());
        let item = total.and_then(|total| total.items.as_ref()?.first());
        let two_days = item.and_then(|item| item.two_days);
        let month = month.map(|(month, total)| AnswerMonth {
            month,
            now: total.as_ref().map(|total| self.now(total)),
            state: total.as_ref().map_or(State::Whole, |total| {
                self.periods(total).state_of_month(month)
            }),
        });
        let said = Said {
            period: self.period(),
            what: &|n| format!("{} that signed an event", fmt::things(n, "key")),
            of: "The keys",
            also: two_days.map(|n| (fmt::number(n), "of them on two days or more".to_owned())),
        };
        said.answer(points, month.as_ref())
    }

    /// The keys of a month, and those that it stands against.
    fn now(&self, total: &AuthorsDoc) -> Option<(u64, Option<Then>)> {
        let item = total.items.as_ref()?.first()?;
        let then = item.against.as_ref().and_then(|against| {
            let then = against.compared.as_ref()?;
            let months = (&*then.start, &*item.start);
            Some(Then {
                value: then.authors,
                month: then_said(&then.start, self.ask.compare),
                reading: reading(&total.coverage, months, against.coverage_changed),
            })
        });
        Some((item.authors, then))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.active_authors", "bb.coverage_month"];
        let source = |of, read: Option<&AuthorsDoc>, json: String| {
            let source = Source::new(&views, as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let period = word(self.period());
        let limit = self.own.limit(MOST_DAYS).to_string();
        let with = [("period", period), ("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &with);
        let (from, to) = self.own.span(&read.over_time.range, self.period());
        let sql = format!(
            "SELECT start, authors\nFROM bb.active_authors\nWHERE period = '{period}' AND start >= '{}' AND start <= '{}'\nORDER BY start",
            fmt::day(from),
            fmt::day(to)
        );
        let mut sources = vec![Source {
            sql: Some(sql),
            ..source(CHART, Some(&read.over_time), document)
        }];
        if let Some((month, total)) = &read.month {
            let compare = self.ask.compare.unwrap_or(Compare::Previous).as_str();
            let with = [("period", "month"), ("compare", compare)];
            let document = self.own.of_month(month, &with);
            sources.push(source(ANSWER, total.as_ref().ok(), document));
        }
        sources
    }
}

/// The keys that are in no number of the page.
fn one_time(doc: &AuthorsDoc) -> Option<Html> {
    Some(match doc.one_time_keys {
        Some(1) => fmt::said("1 one-time key is counted apart."),
        Some(keys) => fmt::said(&format!(
            "{} one-time keys are counted apart.",
            fmt::count(keys)
        )),
        None => {
            let word = state::word("one_time_keys", &doc.missing)?;
            fmt::said(&format!(
                "The one-time keys, which are counted apart: {}.",
                word.label()
            ))
        }
    })
}
