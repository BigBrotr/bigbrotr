//! `/stats/no-holder-left`: the events of each month that no audited holder still has (`bigbrotr.stats.no_holder_left/1`). It
//! says nothing of the relays that this installation does not read.

use bigbrotr_core::doc::{
    CollectionScope, MissingWord, NoHolderLeft, NoHolderLeftDoc, NoHolderLeftItem, Period,
};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, NoHolderLeftAsk, insert_day};

use super::author_volume::rest;
use super::count::kind_said;
use super::kinds::Kinds;
use super::newest::{Newest, Room, newest};
use super::one_month::{ByMonth, if_counted, of_list};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, State, months_failed};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::Params;
use crate::web::blocks::{Answer, CHART, Choices, Source, TABLE, failed};
use crate::web::chart::Value;
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the table of the kinds; the document has them all.
const ROWS: usize = 12;

const HOW: [&str; 4] = [
    "A holder of an event is a relay that gave it to this installation, or that listed its id. An audit asks a relay again for \
     the ids that the record says it has.",
    "An event is here when every holder of it was audited after it was seen there, and on every one of them the copy is gone \
     with no cause that a NIP allows.",
    "Cause stated: the copy is gone on a holder for its retention, a newer version, a deletion or the expiration. Not \
     audited: an event with a holder that no audit covered, so nothing is known of it.",
    "A month is counted after its end, and again when an audit moves its numbers.",
];

pub(super) struct NoneLeft {
    own: Own,
    ask: NoHolderLeftAsk,
    kinds: Kinds,
}

pub(super) struct Read {
    months: NoHolderLeftDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    /// The month of the answer with every kind.
    month: Option<(String, Result<NoHolderLeftDoc, ReadError>)>,
    scope: CollectionScope,
}

impl Asks for NoneLeft {
    const NAME: &'static str = "no_holder_left";
    const PATH: &'static str = "/stats/no-holder-left";
    const NUMBERS: &'static str = "The events that no audited holder still has";
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> NoneLeft {
        let kinds = Kinds::of(p);
        let ask = NoHolderLeftAsk {
            range: range(p),
            kinds: kinds.shown(),
            as_of: p.one("as_of", insert_day),
        };
        NoneLeft { own, ask, kinds }
    }

    fn own(&self) -> &Own {
        &self.own
    }

    fn own_mut(&mut self) -> &mut Own {
        &mut self.own
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let scope = q.collection().await?;
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = NoHolderLeftAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::no_holder_left(q, &ask, paging, budget).await }
        };
        let rows = self.ask.kinds.len();
        let Newest {
            doc: months,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        // the chart can end before the month of the answer: then the months of the first kind alone
        let kind = self.kinds.first();
        let alone = if months.page.next.is_some() {
            let ask = NoHolderLeftAsk {
                kinds: vec![kind],
                ..self.ask.clone()
            };
            Some(stats::no_holder_left(q, &ask, all(), budget).await?)
        } else {
            None
        };
        let own = [Some(&months), alone.as_ref()].into_iter().flatten();
        let own = own.flat_map(|doc| counted(doc).filter(|item| item.kind == kind));
        let own = own.map(|item| &*item.month);
        let goes_on = alone.as_ref().is_some_and(|doc| doc.page.next.is_some());
        let as_of = &months.citation.cut.as_of;
        let month = match self.own.month_of_answer(as_of, own, goes_on) {
            Some((month, range)) => {
                let ask = NoHolderLeftAsk {
                    range,
                    kinds: Vec::new(),
                    ..self.ask.clone()
                };
                // while it waits, the months before it have none of the kind
                let kinds = if_counted(stats::no_holder_left(q, &ask, all(), budget)).await;
                kinds.transpose().map(|kinds| (month, kinds))
            }
            None => None,
        };
        Ok(Read {
            months,
            earlier,
            month,
            scope,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(false);
        fields.push(own.field("kinds", "Only the kinds", "1, 30023"));
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("Kinds", self.kinds.choices(own)),
                ],
            },
            fields,
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.months;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
        };
        let span = self.own.span(&doc.range, Period::Month);
        let why = periods(doc).why_none(&self.own, Some(self.kinds.first()), span);
        let mut question = Question {
            answer: self.answer(read),
            nothing: Some((
                format!("No holder of a {} is known", self.kinds.things(1)),
                why,
            )),
            silent: doc.silent(),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question()
        };
        if question.silent.is_none() {
            let starts = doc.items.iter().flat_map(|items| items.iter());
            let (last, next) = self.own.cut(doc.page.next.as_deref(), starts.map(month_of));
            question.draw(self.over_time(doc, last), &counted, next);
            question.under.extend(of_list(&read.scope));
            let line = "Relays outside this installation may still hold these events";
            question.under.push(Html::text(line));
        }
        if let Some((month, kinds)) = &read.month {
            question.parts.extend(self.each_kind(context, month, kinds));
        }
        (question, counted)
    }
}

fn counted(doc: &NoHolderLeftDoc) -> impl Iterator<Item = &NoHolderLeft> {
    let items = doc.items.iter().flat_map(|items| items.iter());
    items.filter_map(|item| match item {
        NoHolderLeftItem::Counted(item) => Some(item),
        NoHolderLeftItem::NotRecorded(_) => None,
    })
}

fn month_of(item: &NoHolderLeftItem) -> &str {
    match item {
        NoHolderLeftItem::Counted(item) => &item.month,
        NoHolderLeftItem::NotRecorded(item) => &item.month,
    }
}

/// Every holder of one of the events was audited: with none such, no number says whether they are gone.
fn is_audited(item: &NoHolderLeft) -> bool {
    item.not_audited < item.events
}

fn not_audited() -> &'static str {
    MissingWord::NotAudited.label()
}

fn periods(doc: &NoHolderLeftDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: true,
        skipped: &[],
        left_out: &[],
        none: "no event seen",
    }
}

fn first_day(month: &str) -> Option<i64> {
    Date::parse_day(&format!("{month}-01")).map(Date::days)
}

impl NoneLeft {
    /// `last`: a month that the next page has whole.
    fn over_time<'a>(&self, doc: &'a NoHolderLeftDoc, last: Option<&str>) -> OverTime<'a> {
        let is_shown = |month: &str| Some(month) != last;
        let line = |kind: u16| {
            let own = || {
                let of_kind = counted(doc).filter(move |item| item.kind == kind);
                of_kind.filter(|item| is_shown(&item.month))
            };
            let value = |item: &NoHolderLeft| {
                let value = match is_audited(item) {
                    true => State::Whole.drawn(fmt::float(item.none_left)),
                    false => Value::None(not_audited()),
                };
                Some((first_day(&item.month)?, value))
            };
            let cells = |item: &NoHolderLeft| {
                let [events, caused, unknown] =
                    [item.events, item.caused, item.not_audited].map(fmt::count);
                let caused = if is_audited(item) {
                    caused
                } else {
                    not_audited().to_owned()
                };
                Some((first_day(&item.month)?, vec![events, caused, unknown]))
            };
            let items = doc.items.iter().flat_map(|items| items.iter());
            let off = items.filter_map(|item| match item {
                NoHolderLeftItem::NotRecorded(item) if is_shown(&item.month) => {
                    let word = MissingWord::NotRecorded.label();
                    Some((first_day(&item.month)?, Value::None(word)))
                }
                _ => None,
            });
            let mut values: Vec<(i64, Value)> = own().filter_map(value).chain(off).collect();
            values.sort_by_key(|(day, _)| *day);
            Line {
                name: kind_said(kind),
                kind: Some(kind),
                values,
                beside: own().filter_map(cells).collect(),
            }
        };
        OverTime {
            periods: periods(doc),
            what: "Events that no audited holder still has",
            unit: "events with no holder left",
            span: self.own.span(&doc.range, Period::Month),
            most_days: MOST_DAYS,
            lines: self.kinds.shown().into_iter().map(line).collect(),
            is_one_whole: false,
            is_compared: false,
            heads: ["events", "cause stated", not_audited()]
                .map(str::to_owned)
                .into(),
        }
    }

    /// The events of the month of the answer that no holder has, and those of which nothing is known.
    fn answer(&self, read: &Read) -> Option<Answered> {
        let (month, kinds) = read.month.as_ref()?;
        let kind = self.kinds.first();
        let is_own = |item: &&NoHolderLeft| item.kind == kind && item.month == *month;
        let of_month = kinds.as_ref().ok();
        let of_month = of_month.and_then(|doc| counted(doc).find(is_own));
        let item = of_month.or_else(|| counted(&read.months).find(is_own))?;
        let month = month_said(month);
        let things = |n| self.kinds.things(n);
        let answer = if is_audited(item) {
            Answer {
                value: fmt::rounded(item.none_left),
                exact: Some(fmt::number(item.none_left)),
                words: fmt::said(&format!(
                    "{} of {month} that no audited holder still has",
                    things(item.none_left)
                )),
                change: None,
                also: vec![
                    (
                        fmt::number(item.events),
                        format!("{} of {month} had a holder", things(item.events)),
                    ),
                    (
                        fmt::number(item.not_audited),
                        "of them had a holder that was not audited, and are not known".to_owned(),
                    ),
                ],
            }
        } else {
            Answer {
                value: state::unknown(not_audited()),
                words: fmt::said(&format!(
                    "each of the {} {} of {month} had a holder that no audit covered",
                    fmt::count(item.events),
                    things(item.events)
                )),
                ..Answer::default()
            }
        };
        Some(answer.into())
    }

    /// Each kind of the month, the one with the most events first.
    fn each_kind(
        &self,
        context: &Context,
        month: &str,
        kinds: &Result<NoHolderLeftDoc, ReadError>,
    ) -> Option<Block> {
        const HEADS: [Head; 5] = [
            Head::Words("Kind"),
            Head::Number("Events"),
            Head::Number("No holder left"),
            Head::Number("Cause stated"),
            Head::Number("Not audited"),
        ];
        let block = |html| Block {
            id: "kinds",
            head: format!("Each kind, {}", month_said(month)),
            body: Body::Html(html),
            is_wide: true,
        };
        let doc = match kinds {
            Ok(doc) => doc,
            Err(e) => return Some(block(failed("Each kind", e))),
        };
        let mut items: Vec<&NoHolderLeft> = counted(doc).collect();
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.events));
        let row = |item: &&NoHolderLeft| {
            let kind = item.kind.to_string();
            let href = self.own.to(&["cursor"], &[("kinds", &kind)]);
            let known = |n: u64| match is_audited(item) {
                true => fmt::number(n),
                false => state::unknown(not_audited()),
            };
            vec![
                Cell::kind(context, item.kind),
                Cell::counted(fmt::number(item.events), href),
                known(item.none_left).into(),
                known(item.caused).into(),
                fmt::number(item.not_audited).into(),
            ]
        };
        let table = Table {
            what: "The holders of the events of each kind",
            heads: &HEADS,
            rows: items.iter().take(ROWS).map(row).collect(),
        };
        let mut lines = vec![table.into()];
        if items.len() > ROWS || doc.page.next.is_some() {
            let document = self.own.of_month(month, &[("kinds", "")]);
            lines.push(rest(context.json(document)));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let source = |of, read: Option<&NoHolderLeftDoc>, json: String| {
            let source = Source::new(&["bb.no_holder_left"], as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let with = [("kinds", &*kinds), ("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &with);
        let (from, to) = self.own.span(&read.months.range, Period::Month);
        let sql = format!(
            "SELECT month, kind, events, none_left, caused, not_audited\nFROM bb.no_holder_left\nWHERE kind IN ({kinds}) AND month >= '{}' AND month <= '{}'\nORDER BY month, kind",
            fmt::day(from),
            fmt::day(to)
        );
        let mut sources = vec![Source {
            sql: Some(sql),
            ..source(CHART, Some(&read.months), document)
        }];
        if let Some((month, kinds)) = &read.month {
            let document = self.own.of_month(month, &[("kinds", "")]);
            sources.push(source(TABLE, kinds.as_ref().ok(), document));
        }
        sources
    }
}
