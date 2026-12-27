//! `/stats/events`: how many events were seen, by day or by month, of every kind or of some (`bigbrotr.stats.events/1`).

use std::time::SystemTime;

use askama::Template;
use axum::extract::RawQuery;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{
    By, Compare, EventsPerPeriod, MissingWord, MonthCoverage, Period, StatsEventsDoc,
};
use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, EventsAsk, GroupsAsk, Paging, Range, Sort, When, insert_day};

use super::over_time::{MOST_DAYS, OverTime};
use super::{Counted, Field, Question, TIMES, silent};
use crate::http::Problem;
use crate::http::api::stats::{paging, range};
use crate::http::params::{self, Params};
use crate::web::address::Address;
use crate::web::blocks::{Answer, Choice, Choices, Notice, Source, failed};
use crate::web::chart::{self, Chart, Compared, Frame, Rank, Ranking, Tables, Value, Whole};
use crate::web::fmt::{self, DAY_MS, Reading};
use crate::web::head::{Context, Visit};
use crate::web::home::{all, last_month, month_before, month_said};
use crate::web::html::Html;
use crate::web::page::Page;
use crate::web::state;

pub(in crate::web) const PATH: &str = "/stats/events";
const JSON: &str = "/v1/stats/events";
/// A request with no start has the last periods: so many days, or so many months.
const DAYS: i64 = 30;
const MONTHS: i64 = 12;
/// The start of the whole record.
const WHOLE: &str = "1970-01";
/// The rows of the list of what the answer is made of; the document has them all.
const PARTS: usize = 8;
/// The kinds or families of a filter that the words of the page name; the form has them all.
const NAMED: usize = 8;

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
struct Asked {
    own: Address,
    ask: EventsAsk,
    /// Days since 1970-01-01.
    today: i64,
}

/// The documents of the page.
struct Read {
    over_time: StatsEventsDoc,
    month: Option<OfMonth>,
}

/// The last closed month of the request.
struct OfMonth {
    /// `2026-11`.
    month: String,
    /// Its events against those of the month before.
    total: Result<StatsEventsDoc, ReadError>,
    /// Its events by family, or by kind where the request names some.
    parts: Result<StatsEventsDoc, ReadError>,
}

/// A period of the chart.
struct Point {
    /// Its first day, days since 1970-01-01.
    start: i64,
    events: u64,
    is_low: bool,
    /// How its month was read is known.
    is_covered: bool,
    is_closed: bool,
}

pub(in crate::web) async fn events(
    visit: Visit,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Response, Problem> {
    let given = params::pairs(query.as_deref().unwrap_or_default())?;
    let own = Address::of(&given);
    if own.0 != given {
        // a form sends its empty fields too
        return Ok(Redirect::to(&own.to(PATH, &[], &[])).into_response());
    }
    p.one("tables", params::word::<String>);
    let ask = EventsAsk {
        range: range(&mut p),
        groups: GroupsAsk {
            by: By::All,
            kinds: p.list("kinds", params::number),
            families: p.list("family", params::word),
        },
        sort: Sort::Start,
        period: p.one("period", params::word),
        compare: None,
        as_of: p.one("as_of", insert_day),
        without_disk: true,
    };
    let mut of_page = p.page();
    if !own.has("limit") {
        of_page.limit = MOST_DAYS;
    }
    let asked = Asked {
        own,
        ask,
        today: unix_ms(SystemTime::now()).div_euclid(DAY_MS),
    };
    let read = match p.read() {
        Ok(()) => asked.read(&visit, paging(&of_page)).await,
        Err(e) => Err(e),
    };
    let base = Page {
        tables,
        ..visit.page("")
    };
    let notice = match read {
        Ok(read) => return Ok(asked.page(&visit, base, &read).await?.into_response()),
        Err(ReadError::InvalidFilter { errors }) => {
            // the form keeps what was written, and each link leads out of it
            let fields = asked.question(Vec::new()).fields;
            let mut right = asked;
            let is_wrong = |name: &str| errors.iter().any(|error| error.field == name);
            right.own.0.retain(|(name, _)| !is_wrong(name));
            let page = super::page(
                &visit,
                base,
                Question {
                    errors: &errors,
                    fields,
                    ..right.question(Vec::new())
                },
                None,
            );
            return Ok(crate::web::answer(StatusCode::BAD_REQUEST, page));
        }
        Err(ReadError::NoStatistics { .. }) => {
            silent(
                &visit,
                "The events by day and by month",
                MissingWord::NotYet,
            )
            .await?
        }
        Err(e) => return Err(e.into()),
    };
    let page = super::page(&visit, base, asked.question(vec![notice]), None);
    Ok(page.into_response())
}

/// The first day of the month of `start`, `2026-11`.
fn month_of(day: i64) -> String {
    let day = fmt::day(day);
    day.get(..7).unwrap_or(&day).to_owned()
}

/// How the month of `start` was read; `None`: not known.
fn coverage_of<'a>(coverage: &'a [MonthCoverage], start: &str) -> Option<&'a MonthCoverage> {
    let month = start.get(..7).unwrap_or(start);
    coverage.iter().find(|of| of.month == month)
}

fn is_low(coverage: &[MonthCoverage], start: &str) -> bool {
    coverage_of(coverage, start).is_some_and(|of| of.low_coverage)
}

/// Beside a number of a month that few relays gave.
fn low(is_low: bool) -> &'static str {
    if is_low { " (low coverage)" } else { "" }
}

impl Asked {
    fn is_by_month(&self) -> bool {
        self.ask.period == Some(Period::Month)
    }

    fn given(&self, name: &str) -> Option<&str> {
        self.own
            .0
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| &**v)
    }

    /// Some kinds are left out.
    fn is_part(&self) -> bool {
        let GroupsAsk {
            kinds, families, ..
        } = &self.ask.groups;
        !kinds.is_empty() || !families.is_empty()
    }

    async fn read(&self, visit: &Visit, page: Paging<'_>) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let mut ask = self.ask.clone();
        if ask.range.since.is_none() {
            ask.range.since = When::parse(&self.since()).ok();
        }
        let over_time = stats::events(q, &ask, page, budget).await?;
        let month = self.last_month(&over_time.citation.cut.as_of);
        // no statistics are of a month before 1970
        let Some((month, when)) = month.and_then(|m| When::parse(&m).ok().map(|when| (m, when)))
        else {
            return Ok(Read {
                over_time,
                month: None,
            });
        };
        let when = Some(when);
        let total = EventsAsk {
            range: Range {
                since: when,
                until: when,
            },
            period: Some(Period::Month),
            compare: Some(Compare::Previous),
            ..ask
        };
        let parts = EventsAsk {
            groups: GroupsAsk {
                by: if self.is_part() { By::Kind } else { By::Family },
                ..total.groups.clone()
            },
            sort: Sort::Events,
            compare: None,
            ..total.clone()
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

    /// The day on which the numbers end at the latest: that of `as_of`, or yesterday.
    fn newest(&self) -> i64 {
        self.ask.as_of.map_or(self.today - 1, i64::from)
    }

    /// The start of the request, or of one that names none: the last days or months up to its end. Empty for a request by
    /// month.
    fn since(&self) -> String {
        if self.own.has("month") {
            return String::new();
        }
        if let Some(since) = self.given("since") {
            return since.to_owned();
        }
        let named = self.given("until").and_then(fmt::last_day);
        let end = named.map_or(self.newest(), |named| named.min(self.newest()));
        if self.is_by_month() {
            month_of(month_before(end, MONTHS - 1).max(0))
        } else {
            fmt::day((end + 1 - DAYS).max(0))
        }
    }

    /// The first and the last day of the periods of the document, whose last insert day is `cut`: a month is in it with its
    /// first day, and then whole.
    fn span(&self, cut: i64) -> (i64, i64) {
        let since = self.since();
        let month = self.given("month");
        let from = fmt::first_of(month.unwrap_or(&since)).unwrap_or_default();
        let until = month.or(self.given("until"));
        let to = until.and_then(fmt::last_day).unwrap_or(cut);
        if !self.is_by_month() {
            return (from, to);
        }
        let month = month_before(from, 0);
        let from = if month == from {
            from
        } else {
            month_before(from, -1)
        };
        (from, month_before(to, -1) - 1)
    }

    /// The last month, `2026-11`, that is closed at the end of the insert day `as_of` and ends in the request; `None` for a
    /// request that begins after it.
    fn last_month(&self, as_of: &str) -> Option<String> {
        let closed = last_month(as_of)?;
        let named = self.given("month").or(self.given("until"));
        let named = named.and_then(last_month);
        let month = named.map_or(closed.clone(), |named| named.min(closed));
        let from = self.given("month").or(self.given("since"));
        (from.and_then(fmt::first_of) <= fmt::last_day(&month)).then_some(month)
    }

    /// `events of kinds 1, 7`, the words after the number `n`.
    fn what(&self, n: u64) -> String {
        let events = fmt::things(n, "event");
        match self.of_which() {
            Some(which) => format!("{events} of {which}"),
            None => events,
        }
    }

    fn of_which(&self) -> Option<String> {
        let GroupsAsk {
            kinds, families, ..
        } = &self.ask.groups;
        let (one, many, words) = if families.is_empty() {
            let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
            ("kind", "kinds", kinds)
        } else {
            let families = families.iter().map(|f| f.as_str().to_owned());
            ("the family", "the families", families.collect())
        };
        match words.len() {
            0 => None,
            1 => Some(format!("{one} {}", words.join(", "))),
            n if n > NAMED => {
                let first = words.get(..NAMED)?.join(", ");
                Some(format!(
                    "{many} {first} and {} more",
                    fmt::count(u64::try_from(n - NAMED).unwrap_or_default())
                ))
            }
            _ => Some(format!("{many} {}", words.join(", "))),
        }
    }

    /// The question with what can be asked of it, and no number.
    fn question(&self, notices: Vec<Html>) -> Question<'_> {
        let field = |name: &'static str, label, hint| Field {
            id: format!("f-{name}"),
            name: name.to_owned(),
            label,
            value: self.own.values(name).collect::<Vec<_>>().join(", "),
            hint,
            is_wide: false,
            note: None,
        };
        Question {
            name: "events",
            path: PATH,
            address: &self.own,
            answer: None,
            notices,
            errors: &[],
            choices: self.choices(),
            fields: vec![
                field("since", "From", "2026-01, 2026-11-28"),
                field("until", "To", "2026-12, 2026-12-08"),
                field("month", "Only the month", "2026-11"),
                field("kinds", "Only the kinds", "1, 30023"),
                field("as_of", "As counted on", "2026-12-08"),
            ],
            chart: None,
            next: None,
            under: None,
            parts: None,
            how: Vec::new(),
        }
    }

    fn choices(&self) -> Choices {
        let own = &self.own;
        // so many months, the one that still runs with them: the same start by day and by month
        let back = |months| month_of(month_before(self.newest(), months - 1));
        let days = fmt::day(self.newest() + 1 - DAYS);
        let (spans, unnamed) = if self.is_by_month() {
            let spans = [
                ("3 months", back(3)),
                ("12 months", back(MONTHS)),
                ("all", WHOLE.to_owned()),
            ];
            (spans, "12 months")
        } else {
            let spans = [
                ("30 days", days),
                ("3 months", back(3)),
                ("12 months", back(MONTHS)),
            ];
            (spans, "30 days")
        };
        let since = self.given("since");
        let has_end = own.has("until") || own.has("month");
        let spans = spans.map(|(text, start)| {
            let is_unnamed = text == unnamed;
            let given = if is_unnamed { "" } else { &*start };
            Choice {
                text: text.to_owned(),
                href: own.to(PATH, &TIMES, &[("since", given)]),
                is_here: !has_end && since.map_or(is_unnamed, |since| since == start),
            }
        });
        // the days of the whole record are more than a chart can show
        let is_whole = since == Some(WHOLE);
        let without: &[&str] = if is_whole { &TIMES } else { &["cursor"] };
        let by = [("by day", ""), ("by month", "month")].map(|(text, period)| Choice {
            text: text.to_owned(),
            href: own.to(PATH, without, &[("period", period)]),
            is_here: self.is_by_month() != period.is_empty(),
        });
        let mut groups = vec![("Period", spans.into()), ("One column", by.into())];
        if let Some(which) = self.of_which() {
            let every = Choice {
                text: "every kind".to_owned(),
                href: own.to(PATH, &["kinds", "family", "cursor"], &[]),
                is_here: false,
            };
            let these = Choice {
                text: which,
                href: own.to(PATH, &["cursor"], &[]),
                is_here: true,
            };
            groups.push(("Kinds", vec![every, these]));
        }
        Choices { groups }
    }

    async fn page(&self, visit: &Visit, base: Page, read: &Read) -> Result<Html, Problem> {
        let doc = &read.over_time;
        let points = self.points(doc);
        let since = self.since();
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            since: &since,
            document: self.document(&since),
        };
        let span = self.span(counted.last_day());
        let mut question = self.question(Vec::new());
        question.answer = self.answer(&points, read.month.as_ref());
        question.how = HOW.map(fmt::said).into();
        if let Some(word) = state::word("items", &doc.missing) {
            question.notices = vec![silent(visit, "The events", word).await?];
        } else {
            let has_period = !points.is_empty() || span.0 <= span.1.min(counted.last_day());
            question.chart = has_period.then(|| self.over_time(&points, span));
            if points.is_empty() && question.answer.is_none() {
                // no 0: nothing says whether the relays were asked for a time with no event
                question.notices = vec![self.nothing(span, counted.last_day())];
            }
        }
        let of_month = read.month.as_ref();
        question.under = of_month.and_then(|of| read_from(&base.context, of));
        question.parts = of_month.and_then(|of| self.parts(&base.context, of));
        question.next = doc.page.next.as_deref();
        let as_of_ms = counted.as_of_ms();
        let page = Page {
            as_of_ms: Some(as_of_ms),
            sources: self.sources(&base.context, read, &counted, span, as_of_ms),
            ..base
        };
        Ok(super::page(visit, page, question, Some(&counted)))
    }

    fn points(&self, doc: &StatsEventsDoc) -> Vec<Point> {
        let closed = last_month(&doc.citation.cut.as_of).unwrap_or_default();
        let items = doc.items.iter().flatten();
        let point = |item: &EventsPerPeriod| {
            Some(Point {
                start: Date::parse_day(&item.start)?.days(),
                events: item.numbers.events,
                is_low: is_low(&doc.coverage, &item.start),
                is_covered: coverage_of(&doc.coverage, &item.start).is_some(),
                is_closed: !self.is_by_month()
                    || item.start.get(..7).is_some_and(|month| *month <= *closed),
            })
        };
        items.filter_map(point).collect()
    }

    fn over_time(&self, points: &[Point], span: (i64, i64)) -> OverTime {
        let value = |point: &Point| {
            let events = fmt::float(point.events);
            match (point.is_closed, point.is_low) {
                (false, _) => Value::Part(events, "so far".to_owned()),
                (true, true) => Value::Low(events),
                (true, false) => Value::Whole(events),
            }
        };
        OverTime {
            is_by_month: self.is_by_month(),
            what: "Events seen",
            unit: "events",
            span,
            values: points.iter().map(|p| (p.start, value(p))).collect(),
            none: "no event seen",
        }
    }

    /// The events of the last closed month; while it has none, those of the last period that has some.
    fn answer(&self, points: &[Point], month: Option<&OfMonth>) -> Option<Html> {
        let Some(of) = month else {
            return self.last_period(points);
        };
        let total = match &of.total {
            Ok(total) => total,
            Err(e) => {
                let of = format!("The events of {}", month_said(&of.month));
                return Some(failed(&of, e));
            }
        };
        let coverage = &total.coverage;
        let Some(item) = total.items.as_ref()?.first() else {
            return self.last_period(points);
        };
        let events = item.numbers.events;
        let has_low = is_low(coverage, &of.month);
        let change = item.against.as_ref().and_then(|against| {
            let before = against.compared.as_ref()?;
            let (_, name, _) = fmt::civil(Date::parse_day(&before.start)?.days());
            let is_known = [&*of.month, &*before.start].map(|m| coverage_of(coverage, m).is_some());
            let reading = match is_known {
                [true, true] => Reading::of(
                    (is_low(coverage, &before.start), has_low),
                    against.coverage_changed,
                ),
                _ => Reading::Unknown,
            };
            let then = before.numbers.events;
            Some(fmt::against(events, then, fmt::month_name(name), reading))
        });
        let newest = points.last().and_then(|point| {
            let words = match (self.is_by_month(), point.is_closed) {
                (false, _) => format!("on {}{}", fmt::day_said(point.start), low(point.is_low)),
                (true, false) => format!("in {} so far", month_said(&month_of(point.start))),
                (true, true) => return None,
            };
            Some((fmt::number(point.events), words))
        });
        let answer = Answer {
            value: fmt::rounded(events),
            words: fmt::said(&format!(
                "{} seen in {}{}",
                self.what(events),
                month_said(&of.month),
                low(has_low)
            )),
            change,
            also: newest.into_iter().collect(),
        };
        Some(answer.into())
    }

    /// In the place of the answer: no event of the request has a date in its time.
    fn nothing(&self, (from, to): (i64, i64), cut: i64) -> Html {
        // by month the periods start after the request does, when it starts inside a month
        let since = self.given("since").and_then(fmt::first_of).unwrap_or(from);
        let until = self.given("until").and_then(fmt::last_day);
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

    /// The events of the last day or month that has any, while the last closed month has none.
    fn last_period(&self, points: &[Point]) -> Option<Html> {
        let last = points.last()?;
        let when = match (self.is_by_month(), last.is_closed) {
            (false, _) => format!("on {}", fmt::day_said(last.start)),
            (true, true) => format!("in {}", month_said(&month_of(last.start))),
            (true, false) => format!("in {} so far", month_said(&month_of(last.start))),
        };
        let before = points.iter().rev().nth(1);
        let before = before.filter(|p| !self.is_by_month() && p.start + 1 == last.start);
        let answer = Answer {
            value: fmt::rounded(last.events),
            words: fmt::said(&format!(
                "{} seen {when}{}",
                self.what(last.events),
                low(last.is_low)
            )),
            change: before.map(|before| {
                let day = fmt::day_short(before.start);
                let reading = if last.is_covered {
                    Reading::of((before.is_low, last.is_low), false)
                } else {
                    Reading::Unknown
                };
                fmt::against(last.events, before.events, &day, reading)
            }),
            also: Vec::new(),
        };
        Some(answer.into())
    }

    /// The families of the month, or the kinds of the request, each with its share; nothing for one alone.
    fn parts(&self, context: &Context, of: &OfMonth) -> Option<(String, Result<Chart, Html>)> {
        let head = format!("What they were, {}", month_said(&of.month));
        let parts = match &of.parts {
            Ok(parts) => parts,
            Err(e) => return Some((head, Err(failed("What they were", e)))),
        };
        let items = parts.items.as_ref().filter(|items| items.len() > 1)?;
        let named: Vec<(String, String, u64)> = items
            .iter()
            .filter_map(|item| {
                let (name, href) = match (item.group.kind, item.group.family) {
                    (Some(kind), _) => {
                        let with = [("kinds", &*kind.to_string())];
                        let own = || self.own.to(PATH, &["family", "cursor"], &with);
                        let name = format!("kind {kind} {}", Kind(kind).name());
                        let href = context.kind(kind).unwrap_or_else(own);
                        (name.trim_end().to_owned(), href)
                    }
                    (None, family) => {
                        let family = family?.as_str();
                        let href = self.own.to(PATH, &["cursor"], &[("family", family)]);
                        (family.to_owned(), href)
                    }
                };
                Some((name, href, item.numbers.events))
            })
            .collect();
        let rows: Vec<Rank<'_>> = named
            .iter()
            .map(|(name, href, events)| Rank {
                name,
                link: Some(href),
                value: *events,
                before: None,
            })
            .collect();
        let things = if self.is_part() {
            "Kind"
        } else {
            "Family of kinds"
        };
        let frame = Frame {
            id: "made-of",
            what: "What the events are",
            is_narrow: false,
        };
        let ranking = Ranking {
            things,
            unit: "Events",
            whole: Whole::Parts(rows.iter().map(|row| row.value).sum()),
            rows: PARTS,
            compared: Compared::Nothing,
        };
        Some((head, Ok(chart::ranked(&frame, &ranking, &rows))))
    }

    /// One line for each document, with the request that gives it.
    fn sources(
        &self,
        context: &Context,
        read: &Read,
        counted: &Counted<'_>,
        span: (i64, i64),
        as_of_ms: i64,
    ) -> Vec<Source> {
        let views = ["bb.kind_day", "bb.coverage_month"];
        let source = |json: String, sql: Option<String>| Source {
            sql,
            ..Source::new(&views, as_of_ms).of_list(context.json(json))
        };
        let mut sources = vec![source(counted.document.clone(), self.sql(span))];
        if let Some(of) = &read.month {
            let without = ["tables", "since", "until", "limit", "cursor"];
            let of_month = |by, last| {
                let with = [("by", by), ("period", "month"), ("month", &*of.month), last];
                source(self.own.to(JSON, &without, &with), None)
            };
            let split = if self.is_part() { "kind" } else { "family" };
            sources.push(of_month("all", ("compare", "previous")));
            sources.push(of_month(split, ("sort", "events")));
        }
        sources
    }

    /// The address of the document of the chart.
    fn document(&self, since: &str) -> String {
        let period = if self.is_by_month() { "month" } else { "day" };
        let limit = MOST_DAYS.to_string();
        let limit = self.given("limit").unwrap_or(&limit);
        let with = [
            ("by", "all"),
            ("period", period),
            ("since", since),
            ("limit", limit),
        ];
        self.own.to(JSON, &["tables"], &with)
    }

    /// The statement over the documented view that gives the periods of the document. It names their end: the view has the
    /// events with a date after the numbers too.
    fn sql(&self, (from, to): (i64, i64)) -> Option<String> {
        if self.own.has("as_of") {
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
        let (start, name) = if self.is_by_month() {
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

/// How many of the collected relays gave the month of the answer.
fn read_from(context: &Context, of: &OfMonth) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"{{ covered }} of {{ collected }} collected relays {% if let Some(href) = href %}<a href="{{ href }}">covered</a>{% else %}covered{% endif %} {{ month }}{% if is_low %}: low coverage{% endif %}"#,
        ext = "html"
    )]
    struct ReadFrom {
        covered: Html,
        collected: Html,
        href: Option<String>,
        month: String,
        is_low: bool,
    }
    let coverage = coverage_of(&of.total.as_ref().ok()?.coverage, &of.month)?;
    Some(Html::of(&ReadFrom {
        covered: fmt::number(coverage.relays_covered),
        collected: fmt::number(coverage.relays_collected),
        href: context.to("/coverage", &format!("?month={}", of.month)),
        month: month_said(&of.month),
        is_low: coverage.low_coverage,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: where the read of the month or of its parts failed, a notice stands in the place of that block, and no
    // number of another day is given for the month. Source of truth: docs/spec/web.md#speed, "A block whose read fails".
    #[test]
    fn a_failed_read_takes_its_block_alone() {
        let asked = Asked {
            own: Address(Vec::new()),
            ask: EventsAsk::default(),
            today: 20_797,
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
            events: 7,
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
        let (head, parts) = asked.parts(&Context::default(), &of).unwrap();
        assert_eq!(head, "What they were, November 2026");
        let parts = parts.map(|chart| chart.figure).unwrap_err();
        assert!(
            parts
                .as_str()
                .contains("What they were: not read this time"),
            "{parts}"
        );
        assert!(read_from(&Context::default(), &of).is_none());
    }
}
