//! `/stats/delay`: how long after its date an event arrived here for the first time (`bigbrotr.stats.delay/1`). The chart is
//! the histogram of one month: the months of the request are a table under it, because a delay is known by its bucket alone.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{Delay, DelayBounds, Late, Period, StatsDelayDoc};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, DelayAsk, Sort, insert_day};

use super::author_volume::rest;
use super::count::kind_said;
use super::kinds::Kinds;
use super::newest::{Newest, Room, newest};
use super::one_month::with_not_recorded;
use super::over_time::{Earlier, json_of};
use super::own::{Own, whole_of};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table, by_month};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::Params;
use crate::web::blocks::{Answer, CHART, Choices, Source, TABLE, failed};
use crate::web::chart::{self, Axis, Chart, Frame, Looks, Plot, Series, Value};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the table of the kinds; the document has them all.
const ROWS: usize = 12;

const HOW: [&str; 6] = [
    "Delay: the time from the date that the author wrote in the event (created_at) to its first live arrival here, by the \
     clock of this host. Live: a relay sent the event while this installation listened. An event that came from history or an \
     import alone has no delay.",
    "The document has whole seconds in steps that double, so a delay is known by its step: \u{201c}under 64 s\u{201d} is from 32 \
     to 64 s.",
    "A month has a delay when live ran here from its first day: most of what comes live of an earlier month comes late.",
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
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    /// The month of the answer with every kind.
    month: Option<(String, Result<StatsDelayDoc, ReadError>)>,
}

impl Asks for Delays {
    const NAME: &'static str = "delay";
    const PATH: &'static str = "/stats/delay";
    const NUMBERS: &'static str = "The delays of the events";
    const GO_ON: [Go; 3] = [
        Go::Question("arrival_spread"),
        Go::Question("replication"),
        Go::Question("events"),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Delays {
        let kinds = Kinds::of(p);
        let ask = DelayAsk {
            range: range(p),
            kinds: kinds.shown(),
            sort: Sort::Start,
            as_of: p.one("as_of", insert_day),
        };
        Delays { own, ask, kinds }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = DelayAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::delay(q, &ask, paging, budget).await }
        };
        let rows = self.ask.kinds.len();
        let Newest {
            doc: months,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        let kind = self.kinds.first();
        let ask = DelayAsk {
            kinds: vec![kind],
            ..self.ask.clone()
        };
        let whole = whole_of(&months, stats::delay(q, &ask, all(), budget)).await?;
        let counted = |doc: &StatsDelayDoc| {
            let items = doc.items.iter().flatten();
            let items = items.filter(|item| item.kind == kind && item.p50_s.is_some());
            items.map(|item| item.month.clone()).collect()
        };
        let as_of = &months.citation.cut.as_of;
        let docs = (&months, whole.as_ref());
        let month = match self.own.month_of_answer(as_of, docs, counted) {
            Some((month, range)) => {
                let ask = DelayAsk {
                    range,
                    kinds: Vec::new(),
                    sort: Sort::Events,
                    ..self.ask.clone()
                };
                Some((month, stats::delay(q, &ask, all(), budget).await))
            }
            None => None,
        };
        Ok(Read {
            months,
            earlier,
            month,
        })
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
            missing: &doc.missing,
        };
        let periods = periods(doc);
        let items = self.of_month(read);
        let kind = self.kinds.first();
        let first = items.iter().copied().find(|item| item.kind == kind);
        let span = self.own.span(&doc.range, Period::Month);
        let of_kind = || doc.items.iter().flatten().filter(|item| item.kind == kind);
        // the month of the answer, else the newest one that live heard in part, as the first of an installation
        let mut in_part = first.into_iter().chain(of_kind().rev());
        let in_part = in_part.find_map(|item| Some((month_said(&item.month), late_from(item)?)));
        let lead = format!("No live arrival of {}", self.of_things());
        let nothing = if let Some((month, day)) = in_part {
            let lead = format!("No delay of {} of {month}", self.of_things());
            let why = format!(
                "No event came live here on the first day of the month; the next one came on {day}. What came live of the month \
                 can be late, and does not say how fast its events arrive."
            );
            (lead, why)
        } else if of_kind().next().is_some() {
            let why = "The events of these months came from history or an import alone.";
            (lead, why.to_owned())
        } else {
            periods.nothing(lead, &self.own, Some(kind), span)
        };
        let mut question = Question {
            answer: first.and_then(|item| self.answer(&periods, item)),
            nothing: Some(nothing),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            next: doc
                .page
                .next
                .as_deref()
                .map(|next| self.own.to(&[], &[("cursor", next)])),
            what: Some("list of the months"),
            ..self.question()
        };
        let heard: Vec<&Delay> = items
            .iter()
            .filter(|i| i.p50_s.is_some())
            .copied()
            .collect();
        question.chart = histogram(&heard);
        question.under.extend(first.map(|item| {
            let kind = self.kinds.things(item.events);
            fmt::said(&format!(
                "{} of the {} {kind} of {}{} had a live arrival here",
                fmt::count(item.events_live),
                fmt::count(item.events),
                month_said(&item.month),
                periods.state_of(&item.month).words()
            ))
        }));
        if question.silent.is_none() {
            let json = json_of(&question.sources).map(str::to_owned);
            question
                .parts
                .extend(self.months(&periods, doc, json.as_deref()));
        }
        if let Some((month, kinds)) = &read.month {
            question.parts.extend(self.each_kind(context, month, kinds));
        }
        (question, counted)
    }
}

/// `2 to 4 min`: two times in seconds, in one unit.
pub(super) fn from_to(from: u64, to: u64) -> String {
    const YEAR: u64 = 31_557_600;
    let (unit, one) = match from {
        0..60 => ("s", 1),
        60..3_600 => ("min", 60),
        3_600..172_800 => ("h", 3_600),
        172_800..46_000_000 => ("d", 86_400),
        _ => ("years", YEAR),
    };
    let of = |s: u64| s.saturating_add(one / 2) / one;
    format!("{} to {} {unit}", of(from), of(to))
}

/// The first day with a live arrival, `29 December 2026`, of a month that live did not hear from its first day.
fn late_from(item: &Delay) -> Option<String> {
    let day = item.live_from.as_deref()?;
    let is_part = item.events_live > 0 && item.p50_s.is_none();
    let day = Date::parse_day(day).filter(|_| is_part)?;
    Some(fmt::day_said(day.days()))
}

/// `step`, one of `item`, as `under`, or why the month has none.
pub(super) fn of_month(item: &Delay, step: Option<DelayBounds>) -> Html {
    match step {
        Some(step) => under(step),
        None => match late_from(item) {
            Some(day) => state::unknown(&format!("live from {day}")),
            // dated in a month that has not begun
            None if item.events_live > 0 => state::unknown("not known"),
            None => state::unknown("no live arrival"),
        },
    }
}

/// `under 64 s`: the end of the step.
fn under(bounds: DelayBounds) -> Html {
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
    match bounds.from_s() {
        None => "before its date".to_owned(),
        Some(from @ (0 | 1)) => format!("{from} s"),
        Some(from) => from_to(from, bounds.to_s()),
    }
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

fn periods(doc: &StatsDelayDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &doc.skipped_kinds,
        left_out: &[],
        none: "no event seen",
    }
}

/// The events of the month by their delay: the classes of one kind on each other, or a chart for each kind.
fn histogram(items: &[&Delay]) -> Option<Chart> {
    let steps = steps(items);
    let [first, ..] = items else {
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
            month_said(&first.month)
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
        return Some(chart::stacked(&frame, &plot, &classes, Looks::Data));
    }
    let names: Vec<String> = items.iter().map(|item| kind_said(item.kind)).collect();
    let kinds = names.iter().zip(items).map(|(name, item)| Series {
        name,
        values: events(item, &|_| true),
    });
    Some(chart::multiples(&frame, &plot, &kinds.collect::<Vec<_>>()))
}

impl Delays {
    /// "the notes", or "the events of kind 7 reaction".
    fn of_things(&self) -> String {
        format!("the {}", self.kinds.things(2))
    }

    /// The kinds of the page in the month of the answer. The document of the month has them where that of the request, which
    /// begins with its oldest month, does not go so far; and it can have more kinds than a page of it holds.
    fn of_month<'a>(&self, read: &'a Read) -> Vec<&'a Delay> {
        let Some((month, kinds)) = &read.month else {
            return Vec::new();
        };
        let docs = [kinds.as_ref().ok(), Some(&read.months)];
        let of = |kind: u16| {
            let items = docs
                .iter()
                .flatten()
                .flat_map(|doc| doc.items.iter().flatten());
            items
                .filter(|item| item.month == *month)
                .find(|item| item.kind == kind)
        };
        self.kinds.shown().into_iter().filter_map(of).collect()
    }

    fn answer(&self, periods: &Periods<'_>, item: &Delay) -> Option<Answered> {
        let half = item.p50_s?;
        // the value says the whole of it for a half that came before its date
        let after = if half.to_s() == 0 {
            ""
        } else {
            "after its date, "
        };
        let answer = Answer {
            value: under(half).into(),
            words: fmt::said(&format!(
                "{after}half of {} of {}{} that came live had arrived here",
                self.of_things(),
                month_said(&item.month),
                periods.state_of(&item.month).words()
            )),
            change: None,
            also: vec![(of_month(item, item.p95_s), "for 95 % of them".to_owned())],
        };
        Some(answer.into())
    }

    /// Each month of the request, the oldest first, and the way to its histogram; of many the newest ones.
    fn months(
        &self,
        periods: &Periods<'_>,
        doc: &StatsDelayDoc,
        json: Option<&str>,
    ) -> Option<Block> {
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
            Cell::name(
                &format!("{month}{}", periods.state_of(month).words()),
                Some(href),
            )
        };
        let rows: Vec<(String, Vec<Cell>)> = doc
            .items
            .iter()
            .flatten()
            .map(|item| {
                let numbers = [
                    fmt::number(item.events),
                    fmt::number(item.events_live),
                    of_month(item, item.p50_s),
                    of_month(item, item.p95_s),
                ];
                let cells = [to(&item.month)].into_iter().chain(kind(item.kind));
                let cells = cells.chain(numbers.map(Cell::from));
                (item.month.clone(), cells.collect())
            })
            .collect();
        let goes_on = doc.page.next.is_some();
        let rows = with_not_recorded(rows, &doc.not_recorded, goes_on, heads.len());
        if rows.is_empty() {
            return None;
        }
        let table = by_month("The delay of each month", &heads, rows, json);
        Some(Block {
            id: "months",
            head: "Month by month".to_owned(),
            body: Body::Html(table),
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
            Err(e) => return Some(block(failed(None, e))),
        };
        let items = doc.items.as_ref()?.iter();
        let items: Vec<&Delay> = items.filter(|item| item.events_live > 0).collect();
        if items.is_empty() {
            return None;
        }
        let row = |item: &&Delay| {
            let href = self
                .own
                .to(&["cursor"], &[("kinds", &item.kind.to_string())]);
            vec![
                Cell::kind(context, item.kind),
                Cell::counted(fmt::number(item.events_live), href),
                of_month(item, item.p50_s).into(),
                of_month(item, item.p95_s).into(),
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
                context.json(
                    self.own
                        .of_month(month, &[("kinds", ""), ("sort", "events")]),
                ),
            ));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.delay_summary", "bb.delay_first"];
        let source = |of, read: Option<&StatsDelayDoc>, json: String| {
            let source = Source::new(&views, as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let with = [("kinds", &*kinds), ("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &with);
        let (from, to) = self.own.span(&read.months.range, Period::Month);
        // the views have the newest numbers alone
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT month, kind, events, events_live, p50_to_s, p95_to_s\nFROM bb.delay_summary\nWHERE kind IN ({kinds}) AND month >= '{}' AND month <= '{}'\nORDER BY month, kind",
                fmt::day(from),
                fmt::day(to)
            )
        });
        let mut sources = vec![Source {
            sql,
            ..source(CHART, Some(&read.months), document)
        }];
        if let Some((month, kinds)) = &read.month {
            let document = (self.own).of_month(month, &[("kinds", ""), ("sort", "events")]);
            sources.push(source(TABLE, kinds.as_ref().ok(), document));
        }
        sources
    }
}
