//! `/stats/delay`: how long after its date an event arrived here for the first time (`bigbrotr.stats.delay/1`). The chart is
//! the histogram of one month: the months of the request are a table under it, because a delay is known by its bucket alone.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{Delay, DelayBounds, Late, Period, StatsDelayDoc};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, DelayAsk, insert_day};

use super::author_volume::rest;
use super::count::kind_said;
use super::kinds::{Kinds, NOTE};
use super::own::Own;
use super::table::{Cell, Head, Table};
use super::{Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::Params;
use crate::web::blocks::{Answer, Choices, Source, failed};
use crate::web::chart::{self, Axis, Chart, Frame, Plot, Series, Value};
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the table of the kinds; the document has them all.
const ROWS: usize = 12;

const HOW: [&str; 5] = [
    "Delay: the time from the date that the author wrote in the event (created_at) to its first live arrival here, by the \
     clock of this host. Live: a relay sent the event while this installation listened. An event that came from history or an \
     import alone has no delay.",
    "The document has whole seconds in steps that double, so a delay is known by its step: \u{201c}under 64 s\u{201d} is from 32 \
     to 64 s.",
    "Before its date: the event arrived earlier than the time that its author wrote in it.",
    "Late: an hour or more. Sync: the relay sent many old events in the same minute. Backdated: history had already read \
     that time from another relay, and the event was not there. The others have no class.",
    "Gift wraps (kind 1059) are left out: their date is set in the past by design.",
];

/// The classes of an arrival, from the floor of the chart up.
const CLASSES: [(Late, &str); 4] = [
    (Late::No, "under 1 h"),
    (Late::Sync, "late: sync"),
    (Late::Backdated, "late: backdated"),
    (Late::Unclassified, "late: no class"),
];

pub(super) struct Delays {
    own: Own,
    ask: DelayAsk,
    kinds: Kinds,
}

pub(super) struct Read {
    months: StatsDelayDoc,
    /// The last closed month of the request with every kind.
    month: Option<(String, Result<StatsDelayDoc, ReadError>)>,
}

impl Asks for Delays {
    const NAME: &'static str = "delay";
    const PATH: &'static str = "/stats/delay";
    const NUMBERS: &'static str = "The delay of the events";
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Delays {
        let kinds = Kinds::of(p);
        let ask = DelayAsk {
            range: range(p),
            kinds: kinds.shown(),
            as_of: p.one("as_of", insert_day),
        };
        Delays { own, ask, kinds }
    }

    fn own(&self) -> &Own {
        &self.own
    }

    fn own_mut(&mut self) -> &mut Own {
        &mut self.own
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let months = stats::delay(q, &self.ask, self.own.paging(all().limit), budget).await?;
        let month = match self.own.last_month(&months.citation.cut.as_of) {
            Some((month, range)) => {
                let ask = DelayAsk {
                    range,
                    kinds: Vec::new(),
                    ..self.ask.clone()
                };
                Some((month, stats::delay(q, &ask, all(), budget).await))
            }
            None => None,
        };
        Ok(Read { months, month })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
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
        let month = read.month.as_ref().map(|(month, _)| &**month);
        let mut question = Question {
            answer: month.and_then(|month| self.answer(doc, month)),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            next: doc
                .page
                .next
                .as_deref()
                .map(|next| self.own.to(&[], &[("cursor", next)])),
            ..self.question()
        };
        if let Some(month) = month {
            question.chart = self.histogram(doc, month);
            let item = self.item(doc, month);
            question.under.extend(item.map(|item| {
                let kind = self.things(item.events);
                fmt::said(&format!(
                    "{} of the {} {kind} of {} had a live arrival here",
                    fmt::count(item.events_live),
                    fmt::count(item.events),
                    month_said(month)
                ))
            }));
        }
        if question.silent.is_none() {
            question.parts.extend(self.months(doc));
        }
        if let Some((month, kinds)) = &read.month {
            question.parts.extend(self.each_kind(context, month, kinds));
        }
        (question, counted)
    }
}

/// `under 64 s`: the end of the step.
fn under(bounds: Option<DelayBounds>) -> Html {
    let Some(bounds) = bounds else {
        return state::unknown("no live arrival");
    };
    match bounds.to_s() {
        0 => Html::text("before its date"),
        to if to < 120 => fmt::said(&format!("under {to} s")),
        to => {
            let ms = i64::try_from(to.saturating_mul(1_000)).unwrap_or(i64::MAX);
            let parts = fmt::delay(ms).into_iter();
            let parts: Vec<String> = parts.map(|(n, unit)| format!("{n} {unit}")).collect();
            fmt::said(&format!("under {}", parts.join(" ")))
        }
    }
}

/// `4 to 8 s`, `17 to 34 min`: the two ends in one unit.
fn step(bounds: DelayBounds) -> String {
    const YEAR: u64 = 31_557_600;
    let (from, to) = (bounds.from_s(), bounds.to_s());
    let Some(from) = from else {
        return "before its date".to_owned();
    };
    let (unit, one) = match from {
        0 | 1 => return format!("{from} s"),
        2..60 => ("s", 1),
        60..3_600 => ("min", 60),
        3_600..172_800 => ("h", 3_600),
        172_800..46_000_000 => ("d", 86_400),
        _ => ("years", YEAR),
    };
    let of = |s: u64| s.saturating_add(one / 2) / one;
    format!("{} to {} {unit}", of(from), of(to))
}

/// The steps from the first to the last one of `items`, also those with no event.
fn steps(items: &[&Delay]) -> Vec<DelayBounds> {
    let has = |bounds: &DelayBounds| {
        let mut buckets = items.iter().flat_map(|item| &item.buckets);
        buckets.any(|bucket| bucket.bounds == *bounds)
    };
    let every: Vec<DelayBounds> = (-1..=i8::MAX).map_while(DelayBounds::of).collect();
    let first = every.iter().position(has);
    let last = every.iter().rposition(has);
    let known = first
        .zip(last)
        .and_then(|(first, last)| every.get(first..=last));
    known.unwrap_or_default().to_vec()
}

impl Delays {
    /// "note", or "event of kind 7 reaction".
    fn things(&self, n: u64) -> String {
        match self.kinds.first() {
            NOTE => fmt::things(n, "note"),
            kind => format!("{} of {}", fmt::things(n, "event"), kind_said(kind)),
        }
    }

    fn item<'a>(&self, doc: &'a StatsDelayDoc, month: &str) -> Option<&'a Delay> {
        let kind = self.kinds.first();
        let mut items = doc.items.as_ref()?.iter();
        items.find(|item| item.kind == kind && item.month == month)
    }

    fn answer(&self, doc: &StatsDelayDoc, month: &str) -> Option<Html> {
        let item = self.item(doc, month).filter(|item| item.events_live > 0)?;
        let things = self.things(2);
        // the value says the whole of it for a half that came before its date
        let is_before = item.p50_s.is_some_and(|step| step.to_s() == 0);
        let after = if is_before { "" } else { "after its date, " };
        let answer = Answer {
            value: under(item.p50_s),
            words: fmt::said(&format!(
                "{after}half of the {things} of {} that came live had arrived here",
                month_said(month)
            )),
            change: None,
            also: vec![(under(item.p95_s), "for 95 % of them".to_owned())],
        };
        Some(answer.into())
    }

    /// The events of the month by their delay: the classes of one kind on each other, or a chart for each kind.
    fn histogram(&self, doc: &StatsDelayDoc, month: &str) -> Option<Chart> {
        let items: Vec<&Delay> = doc
            .items
            .iter()
            .flatten()
            .filter(|item| item.month == month)
            .collect();
        let steps = steps(&items);
        let [first, ..] = items.as_slice() else {
            return None;
        };
        if steps.is_empty() {
            return None;
        }
        let at = |of: Option<DelayBounds>, words| {
            let place = steps.iter().position(|step| Some(*step) == of)?;
            Some((place, words))
        };
        let marks = [
            at(first.p50_s, "half by here"),
            at(first.p95_s, "95 % by here"),
        ];
        let marks = marks.into_iter().flatten().collect();
        let plot = Plot {
            x: Axis::Buckets {
                names: steps.iter().copied().map(step).collect(),
                log: true,
                marks,
            },
            period: "Time after the date of the event",
            unit: "events",
        };
        let frame = Frame {
            id: "delay",
            what: &format!(
                "First live arrivals of {} by their delay",
                month_said(month)
            ),
            is_narrow: false,
        };
        let events = |item: &Delay, is: &dyn Fn(Late) -> bool| -> Vec<Value> {
            let mut of: BTreeMap<u64, u64> = BTreeMap::new();
            for bucket in item.buckets.iter().filter(|bucket| is(bucket.late)) {
                *of.entry(bucket.bounds.to_s()).or_default() += bucket.events;
            }
            let of = |bounds: &DelayBounds| of.get(&bounds.to_s()).copied().unwrap_or_default();
            steps
                .iter()
                .map(|bounds| Value::Whole(fmt::float(of(bounds))))
                .collect()
        };
        if items.len() == 1 {
            let classes = CLASSES.map(|(late, name)| Series {
                name,
                values: events(first, &|of| of == late),
            });
            return Some(chart::stacked(&frame, &plot, &classes));
        }
        let names: Vec<String> = items.iter().map(|item| kind_said(item.kind)).collect();
        let kinds = names.iter().zip(&items).map(|(name, item)| Series {
            name,
            values: events(item, &|_| true),
        });
        Some(chart::multiples(&frame, &plot, &kinds.collect::<Vec<_>>()))
    }

    /// Each month of the request, the oldest first, and the way to its histogram.
    fn months(&self, doc: &StatsDelayDoc) -> Option<Block> {
        // one kind stands in the row over the chart
        let is_one = self.ask.kinds.len() == 1;
        let kind = |kind: u16| (!is_one).then(|| Cell::name(&kind_said(kind), None));
        let heads: Vec<Head> = [Head::Words("Month")]
            .into_iter()
            .chain((!is_one).then_some(Head::Words("Kind")))
            .chain(["Events", "Arrived live", "Half of them", "95 % of them"].map(Head::Number))
            .collect();
        let to = |month: &str| {
            let href = self
                .own
                .to(&["since", "until", "cursor"], &[("month", month)]);
            Cell::name(month, Some(href))
        };
        let mut rows: Vec<(&str, u16, Vec<Cell>)> = doc
            .items
            .iter()
            .flatten()
            .map(|item| {
                let numbers = [
                    fmt::number(item.events),
                    fmt::number(item.events_live),
                    under(item.p50_s),
                    under(item.p95_s),
                ];
                let cells = [to(&item.month)].into_iter().chain(kind(item.kind));
                let cells = cells.chain(numbers.map(Cell::from));
                (&*item.month, item.kind, cells.collect())
            })
            .collect();
        rows.extend(doc.not_recorded.iter().map(|month| {
            let words = state::unknown("not recorded").into();
            let mut cells = vec![Cell::name(month, None), words];
            cells.resize_with(heads.len(), || Cell::from(Html::default()));
            (&**month, 0, cells)
        }));
        if rows.is_empty() {
            return None;
        }
        rows.sort_by_key(|(month, kind, _)| (*month, *kind));
        let table = Table {
            what: "The delay of each month",
            heads: &heads,
            rows: rows.into_iter().map(|(_, _, cells)| cells).collect(),
        };
        Some(Block {
            id: "months",
            head: "Month by month".to_owned(),
            body: Body::Html(table.into()),
            is_wide: true,
        })
    }

    /// Each kind of the month, the one with the most live arrivals first.
    fn each_kind(
        &self,
        context: &Context,
        month: &str,
        kinds: &Result<StatsDelayDoc, ReadError>,
    ) -> Option<Block> {
        const HEADS: [Head; 4] = [
            Head::Words("Kind"),
            Head::Number("Live"),
            Head::Number("Half"),
            Head::Number("95 %"),
        ];
        let block = |html| Block {
            id: "kinds",
            head: format!("Each kind, {}", month_said(month)),
            body: Body::Html(html),
            is_wide: false,
        };
        let doc = match kinds {
            Ok(doc) => doc,
            Err(e) => return Some(block(failed("Each kind", e))),
        };
        let items = doc.items.as_ref()?.iter();
        let mut items: Vec<&Delay> = items.filter(|item| item.events_live > 0).collect();
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.events_live));
        let row = |item: &&Delay| {
            let href = self
                .own
                .to(&["cursor"], &[("kinds", &item.kind.to_string())]);
            vec![
                Cell::name(&kind_said(item.kind), Some(href)),
                fmt::number(item.events_live).into(),
                under(item.p50_s).into(),
                under(item.p95_s).into(),
            ]
        };
        let table = Table {
            what: "The delay of each kind",
            heads: &HEADS,
            rows: items.iter().take(ROWS).map(row).collect(),
        };
        let mut lines = vec![table.into()];
        if items.len() > ROWS || doc.page.next.is_some() {
            lines.push(rest(
                context.json(self.own.of_month(month, &[("kinds", "")])),
            ));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let source = |json: String, sql: Option<String>| Source {
            sql,
            ..Source::new(&["bb.delay_summary", "bb.delay_first"], as_of_ms)
                .of_list(context.json(json))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let document = self
            .own
            .document(&[], &[("kinds", &*kinds), ("limit", &*limit)]);
        let (from, to) = self.own.span(&read.months.range, Period::Month);
        // the views have the newest numbers alone
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT month, kind, events, events_live, p50_to_s, p95_to_s\nFROM bb.delay_summary\nWHERE kind IN ({kinds}) AND month >= '{}' AND month <= '{}'\nORDER BY month, kind",
                fmt::day(from),
                fmt::day(to)
            )
        });
        let mut sources = vec![source(document, sql)];
        if let Some((month, _)) = &read.month {
            sources.push(source(self.own.of_month(month, &[("kinds", "")]), None));
        }
        sources
    }
}
