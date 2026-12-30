//! `/stats/deletions`: how many deletion and vanish requests were published each month, and what all of them ask for
//! (`bigbrotr.stats.deletions/1`).

use bigbrotr_core::doc::{Compare, Deletions, DeletionsDoc, DeletionsThen, Period};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, DeletionsAsk, insert_day};

use super::count::{
    AnswerMonth, Denominator, Said, Then, against, heads, reading, then_drawn, then_name, then_said,
};
use super::newest::{Newest, Room, newest};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::{Own, whole_of};
use super::periods::{Periods, State, months_failed};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question, Recipe};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{ANSWER, CHART, Choices, Source};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::all;
use crate::web::html::Html;
use crate::web::state;

const DELETION: u16 = 5;
const VANISH: u16 = 62;

const HOW: [&str; 5] = [
    "A request is an event of kind 5 (deletion, NIP-09) or 62 (vanish, NIP-62), counted in the month that its author wrote in \
     it (created_at). One request can name many targets, and many requests can name one.",
    "Only the targets of the request's own author count: a request for the event of another author has no effect.",
    "A marked event stays in the record of this installation. A request asks the relays to delete, and what each relay did is \
     another question.",
    fmt::CHANGE,
    fmt::LOW,
];

pub(super) struct Requests {
    own: Own,
    ask: DeletionsAsk,
}

pub(super) struct Read {
    over_time: DeletionsDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    /// The month of the answer, against another one.
    month: Option<(String, Result<DeletionsDoc, ReadError>)>,
}

impl Asks for Requests {
    const NAME: &'static str = "deletions";
    const PATH: &'static str = "/stats/deletions";
    const NUMBERS: &'static str = "The requests of each month";
    const GO_ON: [Go; 3] = [
        Go::Question("deletion_compliance"),
        Go::Question("no_holder_left"),
        Go::Question("events"),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Requests {
        let ask = DeletionsAsk {
            range: range(p),
            compare: p.one("compare", params::word),
            as_of: p.one("as_of", insert_day),
        };
        Requests { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = DeletionsAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::deletions(q, &ask, paging, budget).await }
        };
        // the two kinds of a request
        let Newest {
            doc: over_time,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(2), read).await?;
        let ask = DeletionsAsk {
            compare: None,
            ..self.ask.clone()
        };
        let whole = whole_of(&over_time, stats::deletions(q, &ask, all(), budget)).await?;
        let counted = |doc: &DeletionsDoc| {
            let items = doc.items.iter().flatten();
            let items = items.filter(|item| item.kind == DELETION);
            items.map(|item| item.month.clone()).collect()
        };
        let as_of = &over_time.citation.cut.as_of;
        let docs = (&over_time, whole.as_ref());
        let month = match self.own.month_of_answer(as_of, docs, counted) {
            Some((month, range)) => {
                let ask = DeletionsAsk {
                    range,
                    compare: self.ask.compare.or(Some(Compare::Previous)),
                    ..self.ask.clone()
                };
                Some((month, stats::deletions(q, &ask, all(), budget).await))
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
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("The numbers", own.compared()),
                ],
            },
            fields: own.time_fields(true),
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
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            answer: self.answer(doc, read.month.as_ref()),
            nothing: Some(periods(doc).nothing(
                "No deletion request seen".to_owned(),
                &self.own,
                Some(DELETION),
                span,
            )),
            silent: state::word("items", &doc.missing),
            how: HOW
                .map(fmt::said)
                .into_iter()
                .chain([Html::of(&Recipe {
                    what: "Events in the whole record that requests mark, every version of them",
                    n: 11,
                })])
                .collect(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            parts: self.parts(doc),
            ..self.question()
        };
        if question.silent.is_none() {
            let starts = doc.items.iter().flatten().map(|item| &*item.month);
            let (last, next) = self.own.cut(doc.page.next.as_deref(), starts);
            question.draw(self.over_time(doc, last), &counted, next);
        }
        if let Some((month, Ok(total))) = &read.month {
            let has_number = total.items.iter().flatten().next().is_some();
            let line = Denominator::of(&total.coverage, month, has_number);
            question.under.extend(line.map(|line| line.line(context)));
        }
        (question, counted)
    }
}

fn periods(doc: &DeletionsDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: Some(&doc.coverage),
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &doc.skipped_kinds,
        left_out: &[],
        none: "no request seen",
    }
}

fn first_day(item: &Deletions) -> String {
    format!("{}-01", item.month)
}

impl Requests {
    fn over_time<'a>(&self, doc: &'a DeletionsDoc, last: Option<&str>) -> OverTime<'a> {
        let periods = periods(doc);
        let line = |(kind, name): (u16, &str)| {
            let own = || {
                let of_kind = doc
                    .items
                    .iter()
                    .flatten()
                    .filter(move |item| item.kind == kind);
                of_kind.filter(|item| Some(&*item.month) != last)
            };
            let cells = |item: &Deletions| {
                let requests = |then: &DeletionsThen| fmt::count(then.requests);
                let cells = against(item.against.as_ref(), requests);
                Some((Date::parse_day(&first_day(item))?.days(), cells))
            };
            let then = |item: &Deletions| {
                let requests = |then: &DeletionsThen| fmt::float(then.requests);
                let then = then_drawn(item.against.as_ref(), requests)?;
                Some((Date::parse_day(&first_day(item))?.days(), then))
            };
            let points = own().filter_map(|item| periods.point(&first_day(item), item.requests));
            Line {
                name: name.to_owned(),
                kind: Some(kind),
                values: points.map(|point| point.drawn()).collect(),
                beside: own().filter_map(cells).collect(),
                then: own().filter_map(then).collect(),
            }
        };
        let kinds = [(DELETION, "deletion requests"), (VANISH, "vanish requests")];
        OverTime {
            periods,
            what: "Requests",
            unit: "requests",
            span: self.own.span(&doc.range, Period::Month),
            most_days: MOST_DAYS,
            lines: kinds.map(line).into(),
            is_one_whole: false,
            against: self.ask.compare.map(then_name),
            heads: heads(self.ask.compare),
        }
    }

    fn answer(
        &self,
        doc: &DeletionsDoc,
        month: Option<&(String, Result<DeletionsDoc, ReadError>)>,
    ) -> Option<Answered> {
        let known = |total: &DeletionsDoc| {
            let item = |kind| total.items.as_ref()?.iter().find(|item| item.kind == kind);
            (
                item(DELETION).map(|item| self.now(total, item)),
                item(VANISH).map(|item| item.requests),
            )
        };
        let vanish = month.and_then(|(_, total)| known(total.as_ref().ok()?).1);
        let own = doc
            .items
            .iter()
            .flatten()
            .filter(|item| item.kind == DELETION);
        let points: Vec<_> = own
            .filter_map(|item| periods(doc).point(&first_day(item), item.requests))
            .collect();
        let month = month.map(|(month, total)| AnswerMonth {
            month,
            now: total.as_ref().map(|total| known(total).0),
            state: total
                .as_ref()
                .map_or(State::Whole, |total| periods(total).state_of_month(month)),
        });
        let said = Said {
            period: Period::Month,
            what: &|n| format!("deletion {}", fmt::things(n, "request")),
            of: "The requests",
            also: vanish.map(|n| {
                (
                    fmt::number(n),
                    format!("vanish {}", fmt::things(n, "request")),
                )
            }),
        };
        said.answer(&points, month.as_ref())
    }

    fn now(&self, total: &DeletionsDoc, item: &Deletions) -> (u64, Option<Then>) {
        let then = item.against.as_ref().and_then(|against| {
            let then = against.compared.as_ref()?;
            let months = (&*then.month, &*item.month);
            Some(Then {
                value: then.requests,
                month: then_said(&format!("{}-01", then.month), self.ask.compare),
                reading: reading(&total.coverage, months, against.coverage_changed),
            })
        });
        (item.requests, then)
    }

    /// What every request asks for, and the events that they mark: each a count of the whole record at the insert day.
    fn parts(&self, doc: &DeletionsDoc) -> Vec<Block> {
        let table = |heads: [Head; 2], rows: Vec<(&str, u64)>, what| {
            let row = |(name, n): (&str, u64)| vec![Cell::name(name, None), fmt::number(n).into()];
            let table = Table {
                what,
                heads: &heads,
                rows: rows.into_iter().map(row).collect(),
            };
            Body::Html(table.into())
        };
        let silent = |path| {
            let word = state::word(path, &doc.missing)?;
            let newest = self.own.to(&["as_of", "cursor"], &[]);
            let newest = self
                .own
                .address
                .has("as_of")
                .then(|| newest_numbers(newest));
            Some(Body::Missing(word, newest))
        };
        let targets = doc.targets.as_ref().map(|t| {
            let rows = vec![
                ("an event of the author", t.id),
                (
                    "an event that is not stored, so its author is not known",
                    t.id_not_stored,
                ),
                ("a coordinate of the author", t.coordinate),
                ("the author, in a vanish request", t.vanish),
            ];
            table(
                [Head::Words("What a request names"), Head::Number("Targets")],
                rows,
                "The targets of the requests",
            )
        });
        let marked = doc.marked.as_ref().map(|m| {
            let rows = vec![
                (
                    "deletion, by the id of the event",
                    m.deletion_requested_by_id,
                ),
                (
                    "deletion, by its coordinate",
                    m.deletion_requested_by_coordinate,
                ),
                ("vanish: every event of the author", m.vanish_requested),
            ];
            table(
                [Head::Words("Request"), Head::Number("Current events")],
                rows,
                "The current events that a request marks",
            )
        });
        let block = |id, head: &str, body: Option<Body>| {
            Some(Block {
                id,
                head: head.to_owned(),
                body: body?,
                is_wide: false,
            })
        };
        let targets = block(
            "targets",
            "What all requests name",
            targets.or_else(|| silent("targets")),
        );
        let marked = block(
            "marked",
            "Current events that a request marks",
            marked.or_else(|| silent("marked")),
        );
        targets.into_iter().chain(marked).collect()
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.kind_day", "bb.deletion", "bb.current"];
        let source = |of, read: Option<&DeletionsDoc>, json: String| {
            let source = Source::new(&views, as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let (from, to) = self.own.span(&read.over_time.range, Period::Month);
        // the views have the newest numbers alone
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT toStartOfMonth(day) AS month, kind, sum(events) AS requests\nFROM bb.kind_day\nWHERE kind IN ({DELETION}, {VANISH}) AND day >= '{}' AND day <= '{}'\nGROUP BY month, kind\nORDER BY month, kind",
                fmt::day(from),
                fmt::day(to)
            )
        });
        let limit = [("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &limit);
        let mut sources = vec![Source {
            sql,
            ..source(CHART, Some(&read.over_time), document)
        }];
        if let Some((month, total)) = &read.month {
            let compare = self.ask.compare.unwrap_or(Compare::Previous).as_str();
            let document = self.own.of_month(month, &[("compare", compare)]);
            sources.push(source(ANSWER, total.as_ref().ok(), document));
        }
        sources
    }
}

/// The way to the numbers of the newest insert day.
fn newest_numbers(href: String) -> Html {
    #[derive(askama::Template)]
    #[template(
        source = r#"<p class="more"><a href="{{ href }}">The newest numbers, which have it</a></p>"#,
        ext = "html"
    )]
    struct Newest {
        href: String,
    }
    Html::of(&Newest { href })
}
