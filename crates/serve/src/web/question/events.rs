//! `/stats/events`: how many events were seen, by day or by month, of every kind or of some (`bigbrotr.stats.events/1`).

use std::collections::BTreeMap;

use bigbrotr_core::doc::{By, Compare, EventsPerPeriod, EventsThen, Period, StatsEventsDoc};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, EventsAsk, GroupsAsk, Sort, insert_day};

use super::count::{
    Denominator, LastMonth, Months, Point, Said, Then, against, coverage_of, heads, kind_said,
    of_which, reading, then_said,
};
use super::over_time::{Line, MOST_DAYS, OverTime, is_long, most_days};
use super::own::{Own, word};
use super::{Asks, Block, Body, Counted, Question};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{Choice, Choices, Notice, Source, failed};
use crate::web::chart::{self, Compared, Frame, Rank, Ranking, Whole};
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::state;

/// The rows of the list of what the answer is made of; the document has them all.
const PARTS: usize = 8;
/// The kinds of a request that have a chart each; the sum of more has one.
const SIDE_BY_SIDE: std::ops::RangeInclusive<usize> = 2..=6;

const HOW: [&str; 4] = [
    "An event counts once, however many relays had it, in the day and the month that its author wrote in it \
     (created_at). An author can write any date, and history is still read, so a month of the past can grow.",
    "Seen: this installation received it from a relay or from an import. An event that was deleted or removed later \
     stays in the count. A kind that the configuration skips has none.",
    "Low coverage: fewer than 0.8 of the collected relays gave the month, by their number or weighted by their events. \
     Its columns are hatched: they can be low because this installation read less.",
    "A change is between two closed months. It has no percent when the two were read from different parts of the relays.",
];

/// What the page asks: the parameters of the document as the reader gave them.
pub(super) struct Events {
    own: Own,
    ask: EventsAsk,
    /// What the answer is split by.
    parts: By,
    /// The days or months of the chart at most.
    days: u16,
}

/// The documents of the page.
pub(super) struct Read {
    over_time: StatsEventsDoc,
    month: Option<OfMonth>,
}

/// The last closed month of the request.
struct OfMonth {
    /// `2026-11`.
    month: String,
    /// Its events against those of another month.
    total: Result<StatsEventsDoc, ReadError>,
    /// Its events by what they are.
    parts: Result<StatsEventsDoc, ReadError>,
}

impl Asks for Events {
    const NAME: &'static str = "events";
    const PATH: &'static str = "/stats/events";
    const NUMBERS: &'static str = "The events by day and by month";
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Events {
        let days = most_days(&own.address);
        let mut kinds: Vec<u16> = p.list("kinds", params::number);
        kinds.sort_unstable();
        kinds.dedup();
        let ask = EventsAsk {
            range: range(p),
            groups: GroupsAsk {
                by: By::All,
                kinds,
                families: p.list("family", params::word),
            },
            sort: Sort::Start,
            period: p.one("period", params::word),
            compare: p.one("compare", params::word),
            as_of: p.one("as_of", insert_day),
            without_disk: true,
        };
        let is_part = !ask.groups.kinds.is_empty() || !ask.groups.families.is_empty();
        let parts = p.one("by", |text| match params::word(text)? {
            By::Family | By::Nip if is_part => Err("only kind with a filter".to_owned()),
            by => Ok(by),
        });
        // the chart is of all of them together, which is no list of what they are
        let parts = parts.filter(|by| *by != By::All);
        let start = if is_part { By::Kind } else { By::Family };
        Events {
            own,
            ask,
            parts: parts.unwrap_or(start),
            days,
        }
    }

    fn rows(&self) -> u16 {
        if self.is_side_by_side() {
            all().limit
        } else {
            // also for a long filter: the document starts at the oldest day, and the chart takes its last ones
            MOST_DAYS
        }
    }

    fn own(&self) -> &Own {
        &self.own
    }

    fn own_mut(&mut self) -> &mut Own {
        &mut self.own
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(self.rows());
        let ask = self.with(self.split());
        let over_time = stats::events(q, &ask, paging, budget).await?;
        let Some((month, range)) = self.own.last_month(&over_time.citation.cut.as_of) else {
            return Ok(Read {
                over_time,
                month: None,
            });
        };
        let total = EventsAsk {
            range,
            period: Some(Period::Month),
            compare: self.ask.compare.or(Some(Compare::Previous)),
            ..self.ask.clone()
        };
        let parts = EventsAsk {
            range,
            period: Some(Period::Month),
            sort: Sort::Events,
            compare: None,
            ..self.with(self.parts)
        };
        let total = stats::events(q, &total, all(), budget);
        let parts = stats::events(q, &parts, all(), budget);
        let (total, parts) = visit.both(total, parts).await;
        Ok(Read {
            over_time,
            month: Some(OfMonth {
                month,
                total,
                parts,
            }),
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
        fields.insert(3, own.field("kinds", "Only the kinds", "1, 30023"));
        if is_long(&own.address) {
            fields.push(own.field("period", "One column for each", "day, month"));
        }
        Question {
            choices: self.choices(),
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
        let points = self.points(doc);
        let span = self.own.span(&doc.range, self.period());
        let month = read.month.as_ref();
        let mut question = Question {
            answer: self.answer(&points, month),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, span, counted.as_of_ms()),
            ..self.question()
        };
        if question.silent.is_none() {
            let next = doc.page.next.as_deref();
            if !points.is_empty() || span.0 <= span.1.min(counted.last_day()) {
                let (over_time, next) = self.over_time(doc, &points, span, next);
                question.draw(over_time, &counted, next);
            }
            if points.is_empty() && question.answer.is_none() {
                // no 0: nothing says whether the relays were asked for a time with no event
                question.notices = vec![self.nothing(span, counted.last_day())];
            }
        }
        if let Some(of) = month {
            let total = of.total.as_ref().ok();
            let line = total.and_then(|doc| Denominator::of(&doc.coverage, &of.month));
            question.under = line.map(|line| line.line(context)).into_iter().collect();
            question.parts = self.parts(context, of).into_iter().collect();
        }
        (question, counted)
    }
}

impl Events {
    fn period(&self) -> Period {
        self.ask.period.unwrap_or(Period::Day)
    }

    /// The kinds of the request have a chart each.
    fn is_side_by_side(&self) -> bool {
        SIDE_BY_SIDE.contains(&self.ask.groups.kinds.len())
    }

    /// What an item of the chart counts.
    fn split(&self) -> By {
        if self.is_side_by_side() {
            By::Kind
        } else {
            By::All
        }
    }

    fn with(&self, by: By) -> EventsAsk {
        EventsAsk {
            groups: GroupsAsk {
                by,
                ..self.ask.groups.clone()
            },
            ..self.ask.clone()
        }
    }

    /// Some kinds are left out.
    fn is_part(&self) -> bool {
        !self.ask.groups.kinds.is_empty() || !self.ask.groups.families.is_empty()
    }

    /// `events of kinds 1, 7`, the words after the number `n`.
    fn what(&self, n: u64) -> String {
        let events = fmt::things(n, "event");
        match of_which(&self.own) {
            Some(which) => format!("{events} of {which}"),
            None => events,
        }
    }

    fn choices(&self) -> Choices {
        let own = &self.own;
        let every = Choice {
            text: "every kind".to_owned(),
            href: own.to(&["kinds", "family", "by", "cursor"], &[]),
            is_here: false,
        };
        if is_long(&own.address) {
            // each other link would have the filter once more: the form, which is open, has it once
            return Choices {
                groups: vec![("Kinds", vec![every])],
            };
        }
        let by = [("by day", Period::Day), ("by month", Period::Month)];
        let mut groups = vec![
            ("Period", own.spans(self.period())),
            ("One column", own.by(&by, self.period(), Period::Day)),
        ];
        if let Some(which) = of_which(own) {
            let these = Choice {
                text: which,
                href: own.to(&["cursor"], &[]),
                is_here: true,
            };
            groups.push(("Kinds", vec![every, these]));
        }
        groups.push(("The numbers", own.compared()));
        Choices { groups }
    }

    fn months<'a>(&self, doc: &'a StatsEventsDoc) -> Months<'a> {
        Months {
            period: self.period(),
            as_of: &doc.citation.cut.as_of,
            coverage: &doc.coverage,
        }
    }

    /// The events of each period, those of the kinds side by side together.
    fn points(&self, doc: &StatsEventsDoc) -> Vec<Point> {
        let months = self.months(doc);
        let mut sums: BTreeMap<&str, u64> = BTreeMap::new();
        for item in doc.items.iter().flatten() {
            *sums.entry(&item.start).or_default() += item.numbers.events;
        }
        let points = sums.into_iter();
        points
            .filter_map(|(start, events)| months.point(start, events))
            .collect()
    }

    /// The chart, and the way to the periods after it.
    fn over_time(
        &self,
        doc: &StatsEventsDoc,
        points: &[Point],
        span: (i64, i64),
        next: Option<&str>,
    ) -> (OverTime, Option<String>) {
        let items = || doc.items.iter().flatten();
        let cells = |item: &EventsPerPeriod| {
            let events = |then: &EventsThen| fmt::count(then.numbers.events);
            let cells = against(item.against.as_ref(), events);
            Some((Date::parse_day(&item.start)?.days(), cells))
        };
        let mut over_time = OverTime {
            period: self.period(),
            what: "Events seen",
            unit: "events",
            span,
            most_days: self.days,
            lines: Vec::new(),
            is_one_whole: false,
            heads: heads(self.ask.compare),
            none: "no event seen",
        };
        if !self.is_side_by_side() {
            over_time.lines = vec![Line {
                name: String::new(),
                values: points.iter().map(Point::drawn).collect(),
                beside: items().filter_map(cells).collect(),
            }];
            let next = next.map(|next| self.own.to(&[], &[("cursor", next)]));
            return (over_time, next);
        }
        // the document can end between two kinds of one period, which is then on the page after it
        let last = next
            .and_then(|_| items().next_back())
            .map(|item| &*item.start);
        let months = self.months(doc);
        let of_kind = |kind: &u16| {
            let own = items().filter(|item| item.group.kind == Some(*kind));
            let own = || own.clone().filter(|item| Some(&*item.start) != last);
            let points = own().filter_map(|item| months.point(&item.start, item.numbers.events));
            Line {
                name: kind_said(*kind),
                values: points.map(|point| point.drawn()).collect(),
                beside: own().filter_map(cells).collect(),
            }
        };
        over_time.lines = self.ask.groups.kinds.iter().map(of_kind).collect();
        let next = last.map(|start| self.own.to(&["cursor", "month"], &[("since", start)]));
        (over_time, next)
    }

    /// The events of the last closed month; while it has none, those of the last period that has some.
    fn answer(&self, points: &[Point], month: Option<&OfMonth>) -> Option<Html> {
        let month = month.map(|of| LastMonth {
            month: &of.month,
            now: of.total.as_ref().map(|total| self.now(total)),
            is_low: of.total.as_ref().is_ok_and(|total| {
                coverage_of(&total.coverage, &of.month).is_some_and(|of| of.low_coverage)
            }),
        });
        let said = Said {
            period: self.period(),
            what: &|n| format!("{} seen", self.what(n)),
            of: "The events",
            also: None,
        };
        // the sum of the kinds side by side is in no document
        let points = if self.is_side_by_side() { &[] } else { points };
        said.answer(points, month.as_ref())
    }

    /// The events of a month, and those that it stands against.
    fn now(&self, total: &StatsEventsDoc) -> Option<(u64, Option<Then>)> {
        let item: &EventsPerPeriod = total.items.as_ref()?.first()?;
        let then = item.against.as_ref().and_then(|against| {
            let then = against.compared.as_ref()?;
            let months = (&*then.start, &*item.start);
            Some(Then {
                value: then.numbers.events,
                month: then_said(&then.start, self.ask.compare),
                reading: reading(&total.coverage, months, against.coverage_changed),
            })
        });
        Some((item.numbers.events, then))
    }

    /// In the place of the answer: no event of the request has a date in its time.
    fn nothing(&self, (from, to): (i64, i64), cut: i64) -> Html {
        // by month the periods start after the request does, when it starts inside a month
        let since = self
            .own
            .given("since")
            .and_then(fmt::first_of)
            .unwrap_or(from);
        let until = self.own.given("until").and_then(fmt::last_day);
        let last = until.map_or(cut, |until| until.min(cut));
        let why = if since > cut {
            format!("The numbers end on {}.", fmt::day_said(cut))
        } else if from > last {
            let (since, last) = (fmt::day_said(since), fmt::day_said(last));
            format!(
                "No month begins from {since} to {last}, and a month is here with its first day."
            )
        } else {
            let (from, to) = (fmt::day_said(from), fmt::day_said(to.min(cut)));
            format!("None has a date from {from} to {to}.")
        };
        Notice {
            lead: format!("No {} seen", self.what(0)),
            lines: vec![fmt::said(&why)],
            ..Notice::default()
        }
        .into()
    }

    /// The families or NIPs of the month, or the kinds, each with its share; nothing for one alone.
    fn parts(&self, context: &Context, of: &OfMonth) -> Option<Block> {
        let block = |body| Block {
            id: "parts",
            head: format!("What they were, {}", month_said(&of.month)),
            body,
            is_wide: false,
        };
        let parts = match &of.parts {
            Ok(parts) => parts,
            Err(e) => return Some(block(Body::Html(failed("What they were", e)))),
        };
        let items = parts.items.as_ref().filter(|items| items.len() > 1)?;
        let named: Vec<(String, Option<String>, u64)> = items
            .iter()
            .map(|item| {
                let (name, href) = match (&item.group.kind, item.group.family, &item.group.nip) {
                    (Some(kind), ..) => {
                        let with = [("kinds", &*kind.to_string())];
                        let own = || self.own.to(&["family", "by", "cursor"], &with);
                        let href = context.kind(*kind).unwrap_or_else(own);
                        (kind_said(*kind), Some(href))
                    }
                    (None, Some(family), _) => {
                        let family = family.as_str();
                        let href = self.own.to(&["by", "cursor"], &[("family", family)]);
                        (family.to_owned(), Some(href))
                    }
                    (None, None, Some(Some(nip))) => (format!("NIP-{nip}"), None),
                    (None, None, _) => ("defined by no NIP".to_owned(), None),
                };
                (name, href, item.numbers.events)
            })
            .collect();
        let rows: Vec<Rank<'_>> = named
            .iter()
            .map(|(name, href, events)| Rank {
                name,
                link: href.as_deref(),
                value: *events,
                before: None,
            })
            .collect();
        let frame = Frame {
            id: "made-of",
            what: "What the events are",
            is_narrow: false,
        };
        let ranking = Ranking {
            things: match self.parts {
                By::Nip => "NIP that defines the kind",
                By::Family => "Family of kinds",
                By::Kind | By::All => "Kind",
            },
            unit: "Events",
            whole: Whole::Parts(rows.iter().map(|row| row.value).sum()),
            rows: PARTS,
            compared: Compared::Nothing,
        };
        let mut chart = chart::ranked(&frame, &ranking, &rows);
        if !self.is_part() {
            let by = [("by family", ""), ("by NIP", "nip"), ("by kind", "kind")];
            let here = self.own.given("by").unwrap_or_default();
            let by = by.map(|(text, value)| Choice {
                text: text.to_owned(),
                href: self.own.to(&["cursor"], &[("by", value)]) + "#parts",
                is_here: here == value || here == "family" && value.is_empty(),
            });
            let groups = vec![("What they are split by", by.into())];
            let lines = vec![Choices { groups }.into(), chart.figure];
            chart.figure = Html::of(&super::Lines { lines });
        }
        Some(block(Body::Chart(chart)))
    }

    fn sources(
        &self,
        context: &Context,
        read: &Read,
        span: (i64, i64),
        as_of_ms: i64,
    ) -> Vec<Source> {
        let views = ["bb.kind_day", "bb.coverage_month"];
        let source = |json: String, sql: Option<String>| Source {
            sql,
            ..Source::new(&views, as_of_ms).of_list(context.json(json))
        };
        let mut sources = vec![source(self.document(), self.sql(span))];
        // a long filter is not written once more for each of the others
        if let Some(of) = read.month.as_ref().filter(|_| !is_long(&self.own.address)) {
            let compare = self.ask.compare.unwrap_or(Compare::Previous).as_str();
            let of_month = |by, last| {
                let with = [("by", by), ("period", "month"), last];
                source(self.own.of_month(&of.month, &with), None)
            };
            let split = match self.parts {
                By::Nip => "nip",
                By::Family => "family",
                By::Kind | By::All => "kind",
            };
            sources.push(of_month("all", ("compare", compare)));
            let parts = [
                ("by", split),
                ("period", "month"),
                ("compare", ""),
                ("sort", "events"),
            ];
            sources.push(source(self.own.of_month(&of.month, &parts), None));
        }
        sources
    }

    /// The address of the document of the chart.
    fn document(&self) -> String {
        let by = if self.is_side_by_side() {
            "kind"
        } else {
            "all"
        };
        let limit = self.own.limit(self.rows()).to_string();
        let with = [
            ("by", by),
            ("period", word(self.period())),
            ("since", self.own.given("since").unwrap_or_default()),
            ("limit", &*limit),
        ];
        self.own.document(&[], &with)
    }

    /// The statement over the documented view that gives the periods of the document. It names their end: the view has the
    /// events with a date after the numbers too.
    fn sql(&self, (from, to): (i64, i64)) -> Option<String> {
        if self.own.address.has("as_of") {
            // the views have the newest numbers alone
            return None;
        }
        let mut parts = vec![
            format!("day >= '{}'", fmt::day(from)),
            format!("day <= '{}'", fmt::day(to)),
        ];
        let GroupsAsk {
            kinds, families, ..
        } = &self.ask.groups;
        if !kinds.is_empty() {
            let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
            parts.push(format!("kind IN ({})", kinds.join(", ")));
        }
        if !families.is_empty() {
            let families: Vec<&str> = families.iter().map(|f| f.as_str()).collect();
            parts.push(format!("family IN ('{}')", families.join("', '")));
        }
        let (start, name) = if self.period() == Period::Month {
            ("toStartOfMonth(day) AS month", "month")
        } else {
            ("day", "day")
        };
        Some(format!(
            "SELECT {start}, sum(events) AS events\nFROM bb.kind_day\nWHERE {}\nGROUP BY {name}\nORDER BY {name}",
            parts.join(" AND ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::address::Address;

    // Property: where the read of the month or of its parts failed, a notice stands in the place of that block, and no
    // number of another day is given for the month. Source of truth: docs/spec/web.md#speed, "A block whose read fails".
    #[test]
    fn a_failed_read_takes_its_block_alone() {
        let asked = Events {
            own: Own {
                path: Events::PATH,
                address: Address(Vec::new()),
                today: 20_797,
                page: params::Page::default(),
            },
            ask: EventsAsk::default(),
            parts: By::Family,
            days: 400,
        };
        let failed = || {
            Err(ReadError::SearchBuilding {
                progress: 3,
                from: None,
            })
        };
        let of = OfMonth {
            month: "2026-11".to_owned(),
            total: failed(),
            parts: failed(),
        };
        let day = Point {
            start: 20_796,
            value: 7,
            is_low: false,
            is_covered: true,
            is_closed: true,
        };
        let answer = asked.answer(&[day], Some(&of)).unwrap();
        let answer = answer.as_str();
        assert!(
            answer.contains("The events of November 2026: not read this time"),
            "{answer}"
        );
        assert!(!answer.contains("9 December"), "{answer}");
        let block = asked.parts(&Context::default(), &of).unwrap();
        assert_eq!(block.head, "What they were, November 2026");
        let Body::Html(parts) = block.body else {
            panic!("a chart of a read that failed");
        };
        assert!(
            parts
                .as_str()
                .contains("What they were: not read this time"),
            "{parts}"
        );
    }
}
