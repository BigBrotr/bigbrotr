//! `/stats/replication`: on how many relays the events of a month were seen (`bigbrotr.stats.replication/1`).

use bigbrotr_core::doc::{
    CollectionScope, Compare, CountBy, MonthKindCoverage, Period, RelaysBucket, Replication,
    ReplicationDoc, ReplicationThen,
};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, ReplicationAsk, insert_day};

use super::author_volume::rest;
use super::count::{Denominator, against, heads, kind_said, then_said};
use super::kinds::{Kinds, listed};
use super::newest::{Newest, Room, newest};
use super::one_month::{both_if_counted, of_list};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, State, ended_by, is_low, months_failed};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{ANSWER, Answer, CHART, Choice, Choices, Source, TABLE, failed};
use crate::web::chart::{self, Axis, Chart, Frame, Plot, Series, Value};
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the table of a month; the document has them all.
const ROWS: usize = 12;
/// The first number of relays of each of `Bars`: a document has one bucket for each number. The first one is of the
/// events that every relay removed, which only the count at the last audit has.
const FROM: [u32; 10] = [0, 1, 2, 3, 6, 11, 21, 51, 101, 201];
const NOT_RECORDED: &str = "not recorded";
const HELD: &str = "held_at_last_audit";
const CONTENTS: &str = "content_groups";

const SEEN: &str = "Each event of the month counts once, by the number of collected relays that were seen holding it at any time: a relay \
     that gave it, or that listed its id. A relay that removed it later still counts.";
const LEFT: &str = "Each event of the month counts once, by the number of collected relays that were seen holding it, less those where an \
     audit found it gone and that did not give it again. A relay that no audit asked still counts.";
const HOW: [&str; 4] = [
    "The month is the one that the author wrote in the event (created_at). It can still grow, because history is still read.",
    "Left out: the kinds that a relay gives to a party of the event alone ({restricted}), and every kind at the level skip.",
    "Distinct contents: relays that hold the same events count as one.",
    "An event on one relay here can be on relays that this installation does not collect. Low coverage: fewer than 0.8 of \
     the collected relays gave the month for that kind.",
];

pub(super) struct OnRelays {
    own: Own,
    ask: ReplicationAsk,
    kinds: Kinds,
}

pub(super) struct Read {
    over_time: ReplicationDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    month: Option<OfMonth>,
    /// The last insert day of the months that are counted.
    counted_to: String,
    scope: CollectionScope,
}

/// The month of the answer.
struct OfMonth {
    month: String,
    /// The kinds of the page against those of another month.
    total: Result<ReplicationDoc, ReadError>,
    /// Every kind.
    parts: Result<ReplicationDoc, ReadError>,
}

impl Asks for OnRelays {
    const NAME: &'static str = "replication";
    const PATH: &'static str = "/stats/replication";
    const NUMBERS: &'static str = "The relays of each event";
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> OnRelays {
        let kinds = Kinds::of(p);
        let ask = ReplicationAsk {
            range: range(p),
            kinds: kinds.shown(),
            count_by: p
                .one("count_by", params::word)
                .unwrap_or(CountBy::SeenAtAnyTime),
            compare: p.one("compare", params::word),
            as_of: p.one("as_of", insert_day),
        };
        OnRelays { own, ask, kinds }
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
            let ask = ReplicationAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::replication(q, &ask, paging, budget).await }
        };
        let rows = self.ask.kinds.len();
        let Newest {
            doc: over_time,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        let months = if over_time.page.next.is_some() {
            let ask = ReplicationAsk {
                kinds: vec![self.kinds.first()],
                compare: None,
                ..self.ask.clone()
            };
            Some(stats::replication(q, &ask, all(), budget).await?)
        } else {
            None
        };
        let counted = [Some(&over_time), months.as_ref()].into_iter().flatten();
        let counted = counted.flat_map(|doc| doc.items.iter().flatten());
        let counted = counted.filter(|item| item.kind == self.kinds.first());
        let counted = counted.map(|item| &*item.month);
        let goes_on = months.as_ref().is_some_and(|doc| doc.page.next.is_some());
        let counted_to = over_time.citation.cut.as_of.clone();
        let as_of = ended_by(&counted_to, self.is_after_end());
        let Some((month, range)) = self.own.month_of_answer(&as_of, counted, goes_on) else {
            return Ok(Read {
                over_time,
                earlier,
                month: None,
                counted_to,
                scope,
            });
        };
        let total = ReplicationAsk {
            range,
            compare: self.ask.compare.or(Some(Compare::Previous)),
            ..self.ask.clone()
        };
        let parts = ReplicationAsk {
            range,
            kinds: Vec::new(),
            compare: None,
            ..self.ask.clone()
        };
        let total = stats::replication(q, &total, all(), budget);
        let parts = stats::replication(q, &parts, all(), budget);
        let numbers = both_if_counted(visit, total, parts).await;
        let counted_to = match &numbers {
            Some(_) => counted_to,
            None => fmt::last_day(&month).map_or(counted_to, fmt::day),
        };
        Ok(Read {
            over_time,
            earlier,
            month: numbers.map(|(total, parts)| OfMonth {
                month,
                total,
                parts,
            }),
            counted_to,
            scope,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        // the two other counts keep only their last state
        let is_kept = self.ask.count_by == CountBy::SeenAtAnyTime;
        let mut fields = own.time_fields(is_kept);
        fields.push(own.field("kinds", "Only the kinds", "1, 30023"));
        let count_by = [
            ("seen at any time", "", CountBy::SeenAtAnyTime),
            ("held at the last audit", HELD, CountBy::HeldAtLastAudit),
            ("distinct contents", CONTENTS, CountBy::ContentGroups),
        ];
        let count_by = count_by.map(|(text, value, by)| {
            let without: &[&str] = if value.is_empty() {
                &["cursor"]
            } else {
                &["cursor", "as_of"]
            };
            Choice {
                text: text.to_owned(),
                href: own.to(without, &[("count_by", value)]),
                is_here: self.ask.count_by == by,
            }
        });
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("Kinds", self.kinds.choices(own)),
                    ("What is counted", count_by.into()),
                    ("The numbers", own.compared()),
                ],
            },
            fields,
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.over_time;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
        };
        let span = self.own.span(&doc.range, Period::Month);
        let kind = self.kinds.first();
        let mut question = Question {
            answer: read.month.as_ref().and_then(|of| self.answer(of)),
            nothing: Some((
                format!("No {}", self.kinds.things(0)),
                self.periods(doc, &read.counted_to)
                    .why_none(&self.own, Some(kind), span),
            )),
            silent: state::word("items", &doc.missing),
            how: std::iter::once(match self.ask.count_by {
                CountBy::HeldAtLastAudit => LEFT,
                _ => SEEN,
            })
            .chain(HOW)
            .map(|line| fmt::said(&line.replace("{restricted}", &listed(&RESTRICTED))))
            .collect(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question()
        };
        if question.silent.is_none() {
            let (over_time, next) = self.over_time(doc, &read.counted_to);
            question.draw(over_time, &counted, next);
            question.under.extend(of_list(&read.scope));
        }
        if let Some(of) = &read.month {
            let total = of.total.as_ref().ok();
            let line = total.and_then(|total| self.denominator(total, &of.month));
            question.under.extend(line.map(|line| line.line(context)));
            question
                .parts
                .extend(total.and_then(|total| self.histogram(total, &of.month)));
            question.parts.extend(self.parts(context, of));
        }
        (question, counted)
    }
}

/// How the month was read for the kind; `None`: history did not ask for it.
fn coverage_of<'a>(
    coverage: &'a [MonthKindCoverage],
    month: &str,
    kind: u16,
) -> Option<&'a MonthKindCoverage> {
    coverage
        .iter()
        .find(|of| of.month == month && of.kind == kind)
}

fn day_of(month: &str) -> Option<i64> {
    Date::parse_day(&format!("{month}-01")).map(Date::days)
}

impl OnRelays {
    /// "relay", or what stands in its place.
    fn unit(&self) -> &'static str {
        match self.ask.count_by {
            CountBy::ContentGroups => "distinct content",
            _ => "relay",
        }
    }

    /// The two other counts have a month after its end alone.
    fn is_after_end(&self) -> bool {
        self.ask.count_by != CountBy::SeenAtAnyTime
    }

    fn periods<'a>(&self, doc: &'a ReplicationDoc, as_of: &'a str) -> Periods<'a> {
        Periods {
            period: Period::Month,
            as_of,
            // it is by kind
            coverage: None,
            failed: months_failed(&doc.complete),
            is_after_end: self.is_after_end(),
            skipped: &doc.skipped_kinds,
            left_out: &doc.left_out_kinds,
            none: "no event seen",
        }
    }

    /// The part of the events of each month that one relay alone had.
    fn over_time<'a>(
        &self,
        doc: &'a ReplicationDoc,
        counted_to: &'a str,
    ) -> (OverTime<'a>, Option<String>) {
        let periods = self.periods(doc, counted_to);
        let items = || doc.items.iter().flatten();
        let starts = || items().map(|item| &*item.month);
        let (last, next) = self.own.cut(doc.page.next.as_deref(), starts());
        let span = self.own.span(&doc.range, Period::Month);
        // nothing is known of the months after the last one of a document that goes on
        let end = next.as_ref().and_then(|_| last.or(starts().next_back()));
        let end = end.and_then(day_of).map_or(span.1, |day| day - 1);
        let line = |kind: u16| {
            let own = || {
                let of_kind = items().filter(move |item| item.kind == kind);
                of_kind.filter(|item| Some(&*item.month) != last)
            };
            let value = |item: &Replication| {
                let share = item.numbers.one_relay_share * 100.0;
                let of = coverage_of(&doc.coverage, &item.month, kind);
                let is_low = is_low(of.map(|of| of.low_coverage));
                periods.state(&item.month, is_low).drawn(share)
            };
            let mut values: Vec<(i64, Value)> = own()
                .filter_map(|item| Some((day_of(&item.month)?, value(item))))
                .collect();
            // with `compare` the list has the months that those of the request stand against too
            let off = doc.not_recorded.iter().filter_map(|month| day_of(month));
            let off = off.filter(|day| (span.0..=span.1.min(end)).contains(day));
            values.extend(off.map(|day| (day, Value::None(NOT_RECORDED))));
            values.sort_by_key(|(day, _)| *day);
            let cells = |item: &Replication| {
                let n = &item.numbers;
                let mut cells = vec![
                    fmt::count(n.events),
                    n.relays_p50.to_string(),
                    n.relays_p90.to_string(),
                ];
                let share = |then: &ReplicationThen| percent(then.numbers.one_relay_share);
                cells.extend(against(item.against.as_ref(), share));
                Some((day_of(&item.month)?, cells))
            };
            Line {
                name: kind_said(kind),
                kind: Some(kind),
                values,
                beside: own().filter_map(cells).collect(),
            }
        };
        let of = ["events", "relays, median", "relays, 90 %"].map(str::to_owned);
        let mut of: Vec<String> = of.into_iter().chain(heads(self.ask.compare)).collect();
        if let Some(change) = of.last_mut().filter(|_| self.ask.compare.is_some()) {
            // of a share it would read as points
            "relative change".clone_into(change);
        }
        let over_time = OverTime {
            periods,
            what: "Events on one relay",
            unit: "% on one relay",
            span,
            most_days: MOST_DAYS,
            lines: self.kinds.shown().into_iter().map(line).collect(),
            is_one_whole: false,
            is_compared: self.ask.compare.is_some(),
            heads: of,
        };
        (over_time, next)
    }

    fn item<'a>(&self, doc: &'a ReplicationDoc) -> Option<&'a Replication> {
        let kind = self.kinds.first();
        doc.items.as_ref()?.iter().find(|item| item.kind == kind)
    }

    fn denominator<'a>(&self, total: &ReplicationDoc, month: &'a str) -> Option<Denominator<'a>> {
        let kind = self.kinds.first();
        let of = coverage_of(&total.coverage, month, kind);
        (of.is_some() || self.item(total).is_some()).then(|| Denominator {
            month,
            relays: of.map(|of| (of.relays_covered, of.relays_collected)),
            is_low: is_low(of.map(|of| of.low_coverage)),
            kind: Some(kind),
        })
    }

    /// The part of the month that one relay alone had, and the relays of the median event.
    fn answer(&self, of: &OfMonth) -> Option<Answered> {
        let month = month_said(&of.month);
        let total = match &of.total {
            Ok(total) => total,
            Err(e) => {
                return Some(failed(&format!("The relays of the events of {month}"), e).into());
            }
        };
        let item = self.item(total)?;
        let events = format!("of the {}", self.kinds.things(2));
        let of_month = coverage_of(&total.coverage, &of.month, item.kind);
        let is_low = is_low(of_month.map(|of| of.low_coverage));
        let periods = self.periods(total, &total.citation.cut.as_of);
        let state = periods.state(&item.month, is_low);
        let then = item.against.as_ref().and_then(|against| {
            let then = against.compared.as_ref()?;
            let month = then_said(&format!("{}-01", then.month), self.ask.compare);
            let why = if against.coverage_changed {
                ", read from other relays"
            } else {
                ""
            };
            Some(fmt::said(&format!(
                "{month}: {}{why}",
                percent(then.numbers.one_relay_share)
            )))
        });
        let n = &item.numbers;
        let unit = self.unit();
        let on_one = match self.ask.count_by {
            CountBy::HeldAtLastAudit => "held by one relay only at its last audit".to_owned(),
            _ => format!("seen on one {unit} only"),
        };
        let answer = Answer {
            value: fmt::share(n.one_relay_share),
            exact: Some(fmt::share(n.one_relay_share)),
            words: fmt::said(&format!(
                "{events} of {month} were {on_one}{}",
                state.words()
            )),
            change: then,
            also: vec![
                (
                    fmt::number_of(n.relays_p50, unit),
                    "at most, for half of them".to_owned(),
                ),
                (
                    fmt::number_of(n.relays_p90, unit),
                    "at most, for 90 % of them".to_owned(),
                ),
            ],
        };
        Some(answer.into())
    }

    /// The events of the month by the number of their relays, for each kind of the page.
    fn histogram(&self, total: &ReplicationDoc, month: &str) -> Option<Block> {
        let items: Vec<&Replication> = total.items.iter().flatten().collect();
        let most = items
            .iter()
            .flat_map(|item| &item.numbers.buckets)
            .map(|b| b.relays_max)
            .max()?;
        let bars = Bars::up_to(most, self.ask.count_by == CountBy::HeldAtLastAudit);
        let plot = Plot {
            x: Axis::Buckets {
                names: bars.names.clone(),
                log: false,
                marks: Vec::new(),
            },
            period: "Relays that had the event",
            unit: "events",
        };
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut cells = Vec::new();
        for item in &items {
            let counts = bars.events(&item.numbers.buckets);
            let mut sum = 0;
            let of = counts.iter().map(|n| {
                sum += n;
                [*n, sum]
                    .map(|n| percent(fmt::ratio(n, item.numbers.events)))
                    .into()
            });
            cells.push(of.collect::<Vec<Vec<String>>>());
            values.push(
                counts
                    .iter()
                    .map(|n| Value::Whole(fmt::float(*n)))
                    .collect::<Vec<Value>>(),
            );
            names.push(kind_said(item.kind));
        }
        let series: Vec<Series<'_>> = names
            .iter()
            .zip(values)
            .map(|(name, values)| Series { name, values })
            .collect();
        let frame = Frame {
            id: "relays",
            what: "Events by the number of their relays",
            is_narrow: true,
        };
        let mut chart: Chart = match series.as_slice() {
            [one] => chart::columns(&frame, &plot, &one.values),
            many => chart::multiples(&frame, &plot, many),
        };
        let heads = ["share", "up to here"].map(str::to_owned);
        chart.numbers = chart::numbers_beside(&frame, &plot, &series, (&heads, &cells));
        Some(Block {
            id: "relays",
            head: format!("On how many {}s, {}", self.unit(), month_said(month)),
            body: Body::Chart(chart),
            is_wide: false,
        })
    }

    /// Each kind of the month, the one with the most events first.
    fn parts(&self, context: &Context, of: &OfMonth) -> Option<Block> {
        const HEADS: [Head; 6] = [
            Head::Words("Kind"),
            Head::Number("Events"),
            Head::Number("On one relay"),
            Head::Number("Relays, median"),
            Head::Number("Relays, 90 %"),
            Head::Number("Relays covered"),
        ];
        let block = |html| Block {
            id: "kinds",
            head: format!("Each kind, {}", month_said(&of.month)),
            body: Body::Html(html),
            is_wide: true,
        };
        let parts = match &of.parts {
            Ok(parts) => parts,
            Err(e) => return Some(block(failed("Each kind", e))),
        };
        let mut items: Vec<&Replication> = parts.items.as_ref()?.iter().collect();
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.numbers.events));
        let row = |item: &&Replication| {
            let n = &item.numbers;
            let href = self
                .own
                .to(&["cursor"], &[("kinds", &item.kind.to_string())]);
            let covered = coverage_of(&parts.coverage, &item.month, item.kind);
            let covered = covered.map(|c| {
                let of = format!(
                    "{} of {}",
                    fmt::count(c.relays_covered),
                    fmt::count(c.relays_collected)
                );
                fmt::said(&format!(
                    "{of}{}",
                    if c.low_coverage {
                        State::Low.words()
                    } else {
                        ""
                    }
                ))
            });
            vec![
                Cell::kind(context, item.kind),
                Cell::counted(fmt::number(n.events), href),
                fmt::share(n.one_relay_share).into(),
                fmt::number(n.relays_p50).into(),
                fmt::number(n.relays_p90).into(),
                covered
                    .unwrap_or_else(|| state::unknown("not known"))
                    .into(),
            ]
        };
        let table = Table {
            what: "The relays of the events of each kind",
            heads: &HEADS,
            rows: items.iter().take(ROWS).map(row).collect(),
        };
        let mut lines = vec![table.into()];
        if items.len() > ROWS || parts.page.next.is_some() {
            lines.push(rest(context.json(self.of_kinds(&of.month))));
        }
        Some(block(Html::of(&super::Lines { lines })))
    }

    /// The document of every kind of a month.
    fn of_kinds(&self, month: &str) -> String {
        self.own.of_month(month, &[("kinds", ""), ("compare", "")])
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let is_kept = self.ask.count_by == CountBy::SeenAtAnyTime;
        let view = if is_kept {
            "bb.replication"
        } else {
            "bb.replication_month"
        };
        let source = |of, read: Option<&ReplicationDoc>, json: String| {
            let source = Source::new(&[view], as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let kinds = self.kinds.text();
        let with = [("kinds", &*kinds), ("limit", &*limit)];
        let document = self.own.document_after(read.earlier.as_ref(), &[], &with);
        let (from, to) = self.own.span(&read.over_time.range, Period::Month);
        let count_by = match self.ask.count_by {
            CountBy::SeenAtAnyTime => "",
            CountBy::HeldAtLastAudit => "count_by = 'held_at_last_audit' AND ",
            CountBy::ContentGroups => "count_by = 'content_groups' AND ",
        };
        // the views have the newest numbers alone
        let sql = self.ask.as_of.is_none().then(|| {
            format!(
                "SELECT month, kind, sumIf(events, relays = 1) AS one_relay, sum(events) AS on_any\nFROM {view}\nWHERE {count_by}kind IN ({kinds}) AND month >= '{}' AND month <= '{}'\nGROUP BY month, kind\nORDER BY month, kind",
                fmt::day(from),
                fmt::day(to)
            )
        });
        let mut sources = vec![Source {
            sql,
            ..source(CHART, Some(&read.over_time), document)
        }];
        if let Some(of) = &read.month {
            let compare = self.ask.compare.unwrap_or(Compare::Previous).as_str();
            let with = [("kinds", &*kinds), ("compare", compare)];
            let document = self.own.of_month(&of.month, &with);
            sources.push(source(ANSWER, of.total.as_ref().ok(), document));
            let document = self.of_kinds(&of.month);
            sources.push(source(TABLE, of.parts.as_ref().ok(), document));
        }
        sources
    }
}

/// `30.6 %`.
fn percent(share: f64) -> String {
    fmt::percent(share).map_or_else(String::new, |share| format!("{share} %"))
}

/// The columns of a histogram of events by the number of their relays, on every page that has one.
pub(in crate::web) struct Bars {
    pub names: Vec<String>,
    from: Vec<u32>,
}

impl Bars {
    /// The columns up to that of `most` relays. `has_none`: with one for the events on no relay.
    pub(in crate::web) fn up_to(most: u32, has_none: bool) -> Bars {
        let from = FROM.into_iter().filter(|from| *from > 0 || has_none);
        let from = from.take_while(|from| *from <= most).collect();
        let mut bars = Bars {
            names: Vec::new(),
            from,
        };
        let names = bars.from.iter().enumerate();
        bars.names = names
            .map(|(k, from)| match bars.to(k) {
                u32::MAX if *from == most => from.to_string(),
                u32::MAX => format!("{from} or more"),
                to if to == *from => from.to_string(),
                to => format!("{from} to {to}"),
            })
            .collect();
        bars
    }

    /// The most relays of the column `k`.
    fn to(&self, k: usize) -> u32 {
        self.from.get(k + 1).map_or(u32::MAX, |next| next - 1)
    }

    /// The events of `buckets` in each column.
    pub(in crate::web) fn events(&self, buckets: &[RelaysBucket]) -> Vec<u64> {
        let of = |(k, from): (usize, &u32)| {
            let own = buckets
                .iter()
                .filter(|b| b.relays_min >= *from && b.relays_max <= self.to(k));
            own.map(|b| b.events).sum()
        };
        self.from.iter().enumerate().map(of).collect()
    }
}
