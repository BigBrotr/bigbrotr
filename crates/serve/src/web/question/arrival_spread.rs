//! `/stats/arrival-spread`: how long after its first live arrival an event had come live from more relays
//! (`bigbrotr.stats.arrival_spread/1`). The time grows with the number of the relays, so each band of it has its own chart,
//! and no number is of two bands.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadItem, KBand, MissingWord, Period, SpreadBucket,
};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, ArrivalSpreadAsk, Sort, insert_day};

use super::author_volume::rest;
use super::delay::from_to;
use super::kinds::Kinds;
use super::newest::{Newest, Room, newest};
use super::one_month::{ByMonth, not_recorded};
use super::over_time::{Earlier, json_of};
use super::own::Own;
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table, by_month};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::Params;
use crate::web::blocks::{Answer, CHART, Choices, Source, TABLE, failed};
use crate::web::chart::{self, Axis, Chart, Frame, Plot, Series, Value};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::{relay_cells as cells, state};

/// The rows of the table of the kinds; the document has them all.
const ROWS: usize = 12;
/// The parameters of the document of every kind of a month.
const EVERY: [(&str, &str); 2] = [("kinds", ""), ("sort", "events")];
/// An event is counted so many days after its first live arrival: 7 days have ended then.
const COUNTED_AFTER: i64 = 8;

const HOW: [&str; 4] = [
    "Live arrivals at this host only: the time from the first relay that sent the event while this installation listened to \
     the last one that did within 7 days, by the clock of this host. An event that one relay alone sent live is not here.",
    "It does not say how the event came to each relay: clients send to many relays, others send it again, and some relays \
     copy events from others.",
    "The time grows with the number of the relays, so two groups are never one number. Each time is known by its step, and \
     the steps double: \u{201c}under 512 ms\u{201d} is from 256 to 512 ms.",
    "An event is counted 8 days after its first live arrival, so the last days of the numbers have none yet.",
];

pub(super) struct Spread {
    own: Own,
    ask: ArrivalSpreadAsk,
    kinds: Kinds,
}

pub(super) struct Read {
    months: ArrivalSpreadDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    /// The last day whose events are counted, `2026-12-01`.
    counted_to: String,
    /// The month of the answer with every kind.
    month: Option<(String, Result<ArrivalSpreadDoc, ReadError>)>,
}

impl Asks for Spread {
    const NAME: &'static str = "arrival_spread";
    const PATH: &'static str = "/stats/arrival-spread";
    const NUMBERS: &'static str = "The time between the arrivals";
    const GO_ON: [Go; 3] = [
        Go::Question("delay"),
        Go::Question("replication"),
        Go::Question("events"),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Spread {
        let kinds = Kinds::one(p);
        let ask = ArrivalSpreadAsk {
            range: range(p),
            kinds: kinds.shown(),
            sort: Sort::Start,
            as_of: p.one("as_of", insert_day),
        };
        Spread { own, ask, kinds }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = ArrivalSpreadAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::arrival_spread(q, &ask, paging, budget).await }
        };
        let rows = self.ask.kinds.len() * KBand::ALL.len();
        let Newest {
            doc: months,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        let last = Date::parse_day(&months.citation.cut.as_of).map_or(0, Date::days);
        let counted_to = fmt::day(last - COUNTED_AFTER);
        let of = |doc: &ArrivalSpreadDoc| counted(doc).map(|item| item.month.clone()).collect();
        let month = match self.own.month_of_answer(&counted_to, (&months, None), of) {
            Some((month, range)) => {
                let ask = ArrivalSpreadAsk {
                    range,
                    kinds: Vec::new(),
                    // a page has the bands of 83 kinds: those with the most events
                    sort: Sort::Events,
                    ..self.ask.clone()
                };
                Some((month, stats::arrival_spread(q, &ask, all(), budget).await))
            }
            None => None,
        };
        Ok(Read {
            months,
            earlier,
            counted_to,
            month,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
        fields.push(own.field("kinds", "Only the kind", "1"));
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
        let periods = periods(read);
        let bands = self.bands(read);
        let span = self.own.span(&doc.range, Period::Month);
        let next = doc.page.next.as_deref();
        let silent = doc.silent();
        // in the first week no count brings a number, so the word of a month that waits is not said
        let first = doc.first_day.as_deref();
        let first = first.filter(|_| silent == Some(MissingWord::NotYet));
        let mut question = Question {
            answer: self.answer(&periods, &bands),
            nothing: Some(match first {
                Some(day) => (
                    "No number yet: an event has 7 days to arrive on other relays".to_owned(),
                    format!(
                        "The first ones are those of {day}, and come after the end of that day."
                    ),
                ),
                None => periods.nothing(
                    format!("No {} came live from two relays", self.kinds.things(1)),
                    &self.own,
                    Some(self.kinds.first()),
                    span,
                ),
            }),
            silent: silent.filter(|_| first.is_none()),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            next: next.map(|next| self.own.to(&[], &[("cursor", next)])),
            what: Some("list of the months"),
            chart: charts(&bands),
            ..self.question()
        };
        if question.chart.is_some() {
            let line = "Live arrivals at this host only";
            question.under.push(Html::text(line));
        }
        question.parts.extend(by_relays(&periods, &bands));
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

fn counted(doc: &ArrivalSpreadDoc) -> impl Iterator<Item = &ArrivalSpread> {
    let items = doc.items.iter().flat_map(|items| items.iter());
    items.filter_map(|item| match item {
        ArrivalSpreadItem::Counted(item) => Some(item),
        ArrivalSpreadItem::NotRecorded(_) => None,
    })
}

fn periods(read: &Read) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &read.counted_to,
        coverage: None,
        failed: months_failed(&read.months.complete),
        is_after_end: false,
        skipped: &[],
        left_out: &[],
        none: "no event seen",
    }
}

/// `2 relays`, `3 to 4 relays`, `50 relays or more`.
fn relays(band: KBand) -> String {
    let least = u8::from(band);
    let next = KBand::ALL.into_iter().map(u8::from).find(|b| *b > least);
    match next.map(|next| next - 1) {
        None => format!("{least} relays or more"),
        Some(most) if most == least => format!("{least} relays"),
        Some(most) => format!("{least} to {most} relays"),
    }
}

/// `under 512 ms`: the end of the step.
fn under(bucket: SpreadBucket) -> Html {
    let time = match bucket.to_ms {
        to @ 0..2_000 => cells::latency(to),
        to => fmt::quantities(&fmt::delay(i64::try_from(to).unwrap_or(i64::MAX))),
    };
    cells::with("under {}", time)
}

/// `256 to 512 ms`: the two ends in one unit.
fn step(bucket: SpreadBucket) -> String {
    match (bucket.from_ms, bucket.to_ms) {
        (0, _) => "under 1 ms".to_owned(),
        (from, to @ ..1_024) => format!("{from} to {to} ms"),
        (from, to) if from < 1_000 => format!("{from} to {to} ms"),
        (from, to) => from_to((from + 500) / 1_000, (to + 500) / 1_000),
    }
}

/// A small chart for each band: the events by their time, on one axis from the first step to the last one of all of them.
fn charts(bands: &[&ArrivalSpread]) -> Option<Chart> {
    let first = bands.first()?;
    let buckets = || {
        let buckets = bands.iter().flat_map(|band| &band.buckets);
        buckets.map(|bucket| bucket.bounds.to_ms)
    };
    let (least, most) = (buckets().min()?, buckets().max()?);
    let steps = (0..=i8::MAX).map_while(SpreadBucket::from_b);
    let steps = steps.filter(|step| (least..=most).contains(&step.to_ms));
    let steps: Vec<SpreadBucket> = steps.collect();
    let plot = Plot {
        x: Axis::Buckets {
            names: steps.iter().copied().map(step).collect(),
            log: true,
            marks: Vec::new(),
        },
        period: "Time between the first and the last arrival",
        unit: "events",
    };
    let what = format!(
        "Events of {} by the time between their arrivals",
        month_said(&first.month)
    );
    let frame = Frame {
        id: "spread",
        what: &what,
        is_narrow: false,
    };
    let names: Vec<String> = bands
        .iter()
        .map(|band| format!("from {}", relays(band.k_band)))
        .collect();
    let series = names.iter().zip(bands).map(|(name, band)| {
        let events: BTreeMap<u64, u64> = band
            .buckets
            .iter()
            .map(|bucket| (bucket.bounds.to_ms, bucket.events))
            .collect();
        let of = |step: &SpreadBucket| events.get(&step.to_ms).copied().unwrap_or_default();
        let values = steps.iter().map(|step| Value::Whole(fmt::float(of(step))));
        Series {
            name,
            values: values.collect(),
        }
    });
    Some(chart::multiples(&frame, &plot, &series.collect::<Vec<_>>()))
}

/// The columns of the bands, in their order.
const BANDS: [&str; 6] = [
    "2 relays",
    "3 to 4",
    "5 to 9",
    "10 to 19",
    "20 to 49",
    "50 or more",
];

const TIMES: [Head; 4] = [
    Head::Number("Events"),
    Head::Number("Half within"),
    Head::Number("95 % within"),
    Head::Number("All within"),
];

fn times(item: &ArrivalSpread) -> [Cell; 4] {
    [
        fmt::number(item.events).into(),
        under(item.p50_ms).into(),
        under(item.p95_ms).into(),
        under(item.max_ms).into(),
    ]
}

/// The bands of the month of the answer.
fn by_relays(periods: &Periods<'_>, bands: &[&ArrivalSpread]) -> Option<Block> {
    let month = &bands.first()?.month;
    let heads: Vec<Head> = [Head::Words("Live from")]
        .into_iter()
        .chain(TIMES)
        .collect();
    let row = |item: &&ArrivalSpread| {
        let name = Cell::name(&relays(item.k_band), None);
        [name].into_iter().chain(times(item)).collect()
    };
    let table = Table {
        what: "The time between the arrivals, by the number of relays",
        heads: &heads,
        rows: bands.iter().map(row).collect(),
    };
    let state = periods.state_of(month).words();
    Some(Block {
        id: "relays",
        head: format!("By the number of relays, {}{state}", month_said(month)),
        body: Body::Html(table.into()),
        is_wide: true,
    })
}

impl Spread {
    /// The bands of the kind of the page in the month of the answer: the document of the month has them where that of the
    /// request, which begins with its oldest month, does not go so far.
    fn bands<'a>(&self, read: &'a Read) -> Vec<&'a ArrivalSpread> {
        let Some((month, kinds)) = &read.month else {
            return Vec::new();
        };
        let kind = self.kinds.first();
        let of = |doc: &'a ArrivalSpreadDoc| -> Vec<&'a ArrivalSpread> {
            let items = counted(doc).filter(|item| item.month == *month);
            let mut bands: Vec<_> = items.filter(|item| item.kind == kind).collect();
            bands.sort_by_key(|item| u8::from(item.k_band));
            bands
        };
        let bands = kinds.as_ref().map(of).unwrap_or_default();
        if bands.is_empty() {
            of(&read.months)
        } else {
            bands
        }
    }

    /// The time of the band with the most events.
    fn answer(&self, periods: &Periods<'_>, bands: &[&ArrivalSpread]) -> Option<Answered> {
        let item = bands.iter().max_by_key(|item| item.events)?;
        let relays = relays(item.k_band);
        let answer = Answer {
            value: under(item.p50_ms).into(),
            words: fmt::said(&format!(
                "from the first to the last live arrival, for half of the {} of {}{} that came live from {relays}",
                self.kinds.things(2),
                month_said(&item.month),
                periods.state_of(&item.month).words()
            )),
            change: None,
            also: vec![
                (under(item.p95_ms), "for 95 % of them".to_owned()),
                (
                    fmt::number(item.events),
                    format!("came live from {relays}, more than from any other number"),
                ),
            ],
        };
        Some(answer.into())
    }

    /// Each month of the request, the oldest first, and the way to its charts: the time of half of the events, a column for
    /// each number of relays. Of many months the newest ones.
    fn months(
        &self,
        periods: &Periods<'_>,
        doc: &ArrivalSpreadDoc,
        json: Option<&str>,
    ) -> Option<Block> {
        let columns = KBand::ALL.len() + 1;
        let heads: Vec<Head> = [Head::Words("Month")]
            .into_iter()
            .chain(BANDS.map(Head::Number))
            .collect();
        let mut rows: Vec<(String, Vec<Cell>)> = Vec::new();
        let items = doc.items.iter().flat_map(|items| items.iter());
        let mut items = items.peekable();
        while let Some(item) = items.next() {
            let item = match item {
                ArrivalSpreadItem::Counted(item) => item,
                ArrivalSpreadItem::NotRecorded(item) => {
                    rows.push((item.month.clone(), not_recorded(&item.month, columns)));
                    continue;
                }
            };
            let mut of_month = vec![(item.k_band, item.p50_ms)];
            while let Some(ArrivalSpreadItem::Counted(next)) = items.peek() {
                if next.month != item.month {
                    break;
                }
                of_month.push((next.k_band, next.p50_ms));
                items.next();
            }
            let name = self
                .own
                .month_cell(&item.month, periods.state_of(&item.month));
            let cells = KBand::ALL.map(|band| match of_month.iter().find(|(of, _)| *of == band) {
                Some((_, bucket)) => under(*bucket).into(),
                None => state::unknown(periods.none).into(),
            });
            let cells = [name].into_iter().chain(cells).collect();
            rows.push((item.month.clone(), cells));
        }
        if rows.is_empty() {
            return None;
        }
        let name = "The time of half of the events of each month";
        Some(Block {
            id: "months",
            head: "Month by month: half within, by the number of relays".to_owned(),
            body: Body::Html(by_month(name, &heads, rows, json)),
            is_wide: true,
        })
    }

    /// Each kind of the month by its band with the most events, the kind with the most in it first.
    fn each_kind(
        &self,
        context: &Context,
        month: &str,
        kinds: &Result<ArrivalSpreadDoc, ReadError>,
    ) -> Option<Block> {
        const HEADS: [Head; 5] = [
            Head::Words("Kind"),
            Head::Words("Most came from"),
            Head::Number("Events"),
            Head::Number("Half within"),
            Head::Number("95 % within"),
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
        let mut most: BTreeMap<u16, &ArrivalSpread> = BTreeMap::new();
        for item in counted(doc) {
            let of = most.entry(item.kind).or_insert(item);
            if item.events > of.events {
                *of = item;
            }
        }
        if most.is_empty() {
            return None;
        }
        let mut most: Vec<&ArrivalSpread> = most.into_values().collect();
        most.sort_by_key(|item| std::cmp::Reverse(item.events));
        let row = |item: &&ArrivalSpread| {
            let kind = item.kind.to_string();
            let href = self.own.to(&["cursor"], &[("kinds", &kind)]);
            vec![
                Cell::kind(context, item.kind),
                Cell::name(&relays(item.k_band), None),
                Cell::counted(fmt::number(item.events), href),
                under(item.p50_ms).into(),
                under(item.p95_ms).into(),
            ]
        };
        let table = Table {
            what: "The arrivals of each kind",
            heads: &HEADS,
            rows: most.iter().take(ROWS).map(row).collect(),
        };
        let mut lines = vec![table.into()];
        if most.len() > ROWS || doc.page.next.is_some() {
            lines.push(rest(context.json(self.own.of_month(month, &EVERY))));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let source = |of, read: Option<&ArrivalSpreadDoc>, json: String| {
            let source = Source::new(&["bb.arrival_spread"], as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let with = [("kinds", &*kinds), ("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &with);
        let (from, to) = self.own.span(&read.months.range, Period::Month);
        // the view has the newest numbers alone
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT month, k_band, from_ms, to_ms, events\nFROM bb.arrival_spread\nWHERE kind = {kinds} AND month >= '{}' AND month <= '{}'\nORDER BY month, k_band, from_ms",
                fmt::day(from),
                fmt::day(to)
            )
        });
        let mut sources = vec![Source {
            sql,
            ..source(CHART, Some(&read.months), document)
        }];
        if let Some((month, kinds)) = &read.month {
            let document = self.own.of_month(month, &EVERY);
            sources.push(source(TABLE, kinds.as_ref().ok(), document));
        }
        sources
    }
}
