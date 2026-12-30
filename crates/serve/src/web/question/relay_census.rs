//! `/stats/relay-census`: how many relays answered on each ended day of the census, or how many have each value of one fact
//! (`bigbrotr.stats.relay_census/1`).

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    CensusFact, CensusScope, MissingWord, Period, RelayCensus, RelayCensusDoc,
};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::missing::Part;
use bigbrotr_query::stats::{self, Range, RelayCensusAsk, Since, When};

use super::author_volume::rest_of;
use super::newest::{Newest, Room, newest};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::{Own, of_one};
use super::periods::{Periods, months_failed};
use super::table::{self, Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question, said};
use crate::http::api::stats::relay_census_of;
use crate::http::params::Params;
use crate::web::blocks::{ANSWER, Answer, BESIDE, CHART, Choice, Choices, Source, failed};
use crate::web::chart::Value;
use crate::web::fmt;
use crate::web::head::{Context, Visit};
use crate::web::home::all;
use crate::web::html::Html;
use crate::web::person::Person;
use crate::web::relay_cells::cut;
use crate::web::state;

/// The values that have a line: as many as one drawing has room for (docs/spec/web.md#charts).
const LINES: usize = 4;
/// The rows of the table of the values, whose texts strangers write; the document has them all.
const ROWS: usize = 50;

const HOW: [&str; 5] = [
    "A relay answered on a day when a check of the census on that UTC day got an answer from it. Known is every relay that the \
     census had at the end of the day. A day is counted after its end.",
    "Software, version, declared NIPs, requirements, retention and operator are what the relays state in their document \
     (NIP-11). State, health, network and source are those of the relay in this installation at the end of the day. The \
     others are what its newest check got, in the 7 days up to then.",
    "One relay can have several values of a fact, as the NIPs that it declares, or none. So the relays of the values do not \
     add up to all of them.",
    "\u{201c}Of\u{201d} are the relays of which the fact is known: the share is a part of these.",
    "Two relays on one server have one address. An address of a CDN is that of its edge, and is counted apart.",
];

pub(super) struct Census {
    own: Own,
    ask: RelayCensusAsk,
}

pub(super) struct Read {
    days: RelayCensusDoc,
    /// The days that have no room on the page.
    earlier: Option<Earlier>,
    last: Option<Last>,
}

/// The last day of the request that is counted.
struct Last {
    /// `2026-12-08`.
    day: String,
    /// Its values, where `days` ends before it.
    values: Option<Result<RelayCensusDoc, ReadError>>,
    /// The relays of the other scope on it, for the page with no fact.
    other: Option<Result<RelayCensusDoc, ReadError>>,
}

impl Asks for Census {
    const NAME: &'static str = "relay_census";
    const PATH: &'static str = "/stats/relay-census";
    const NUMBERS: &'static str = "The relays of each day";
    const PART: Part = Part::Census;
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Census {
        let ask = relay_census_of(p);
        Census { own, ask }
    }

    fn own(&self) -> &Own {
        &self.own
    }

    fn own_mut(&mut self) -> &mut Own {
        &mut self.own
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = RelayCensusAsk {
                range,
                ..self.ask.clone()
            };
            async move { stats::relay_census(q, &ask, paging, budget).await }
        };
        // nobody knows how many values a day has; those of the last day are a read of their own
        let Newest { doc: days, earlier } = match self.ask.by {
            CensusFact::All => {
                let room = Room {
                    period: Period::Day,
                    rows: 1,
                    page: all().limit,
                };
                newest(&self.own, self.ask.range, room, read).await?
            }
            _ => Newest {
                doc: read(self.ask.range).await?,
                earlier: None,
            },
        };
        let last = if self.goes_on(&days) {
            self.last_counted(visit, &days).await?
        } else {
            None
        };
        let last = last.or_else(|| of_one(&items(&days).last()?.day));
        let Some((day, range)) = last else {
            return Ok(Read {
                days,
                earlier,
                last: None,
            });
        };
        let ask = RelayCensusAsk {
            range,
            ..self.ask.clone()
        };
        let mut last = Last {
            day,
            values: None,
            other: None,
        };
        if self.goes_on(&days) {
            last.values = Some(stats::relay_census(q, &ask, all(), budget).await);
        }
        if self.ask.by == CensusFact::All {
            let ask = RelayCensusAsk {
                scope: self.other(),
                ..ask
            };
            last.other = Some(stats::relay_census(q, &ask, all(), budget).await);
        }
        Ok(Read {
            days,
            earlier,
            last: Some(last),
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let scopes = [
            ("that answered", CensusScope::Answered),
            ("every known one", CensusScope::Known),
        ];
        let scopes = scopes.map(|(text, scope)| Choice {
            text: text.to_owned(),
            href: own.to(
                &["cursor"],
                &[(
                    "scope",
                    given(scope.as_str(), scope == CensusScope::default()),
                )],
            ),
            is_here: self.ask.scope == scope,
        });
        let facts = CensusFact::EVERY.map(|by| Choice {
            text: match by {
                CensusFact::All => "all together".to_owned(),
                by => name(by).to_owned(),
            },
            href: own.to(
                &["cursor"],
                &[("by", given(by.as_str(), by == CensusFact::default()))],
            ),
            is_here: self.ask.by == by,
        });
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Day)),
                    ("Relays", scopes.into()),
                    ("By", facts.into()),
                ],
            },
            fields: own.time_fields(false),
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.days;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
        };
        let span = self.own.span(&doc.range, Period::Day);
        let mut question = Question {
            answer: self.answer(read),
            nothing: Some((
                match self.ask.by {
                    CensusFact::All => "No relay is counted".to_owned(),
                    by => format!("No relay has a value here: {}", name(by)),
                },
                self.why_none(doc, span),
            )),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.earlier.clone(),
            ..self.question()
        };
        let next = doc.page.next.as_deref();
        let next = next.map(|next| self.own.to(&[], &[("cursor", next)]));
        let is_drawn =
            self.ask.by == CensusFact::All || !self.goes_on(doc) && !items(doc).is_empty();
        if question.silent.is_none() && is_drawn {
            question.draw(self.over_time(read), &counted, next);
        } else if let Some(file) = question.sources.first_mut() {
            // the page has no list of the days: the file alone goes on
            file.rest = next.map(|next| (self.own.limit(self.rows()), Some(next)));
        }
        if self.ask.by != CensusFact::All && self.values(read).next().is_some() {
            let lines = [
                (!is_drawn).then_some(
                    "These are too many values for a chart: the table has those of the last day.",
                ),
                (is_drawn && self.values(read).count() > LINES).then_some(
                    "The lines are the four values with the most relays on the last day.",
                ),
                Some("One relay can have several values of a fact, or none."),
            ];
            let lines = lines.into_iter().flatten().map(Html::text);
            question.under.extend(lines);
            question.parts.extend(self.each_value(context, read));
        }
        (question, counted)
    }
}

/// `word` as a parameter: a page with no such parameter has the first one.
fn given(word: &'static str, is_first: bool) -> &'static str {
    if is_first { "" } else { word }
}

/// A fact in the words of the page, those that a relay states with that word.
fn name(by: CensusFact) -> &'static str {
    match by {
        CensusFact::All => "every relay",
        CensusFact::State => "state",
        CensusFact::Health => "health",
        CensusFact::Network => "network",
        CensusFact::Source => "source",
        CensusFact::Country => "country",
        CensusFact::Asn => "AS",
        CensusFact::Cdn => "CDN",
        CensusFact::Ipv6 => "IPv6",
        CensusFact::Software => "stated software",
        CensusFact::Version => "stated version",
        CensusFact::NipDeclared => "declared NIP",
        CensusFact::NipTested => "tested NIP",
        CensusFact::Requires => "stated requirement",
        CensusFact::RetentionDeclared => "stated retention",
        CensusFact::Read => "result of a read",
        CensusFact::Write => "result of a write",
        CensusFact::TlsVerify => "TLS check",
        CensusFact::TlsIssuer => "TLS issuer",
        CensusFact::Operator => "stated operator",
    }
}

/// The value of an item that has none: the operators whose key no other relay states.
const NO_VALUE: &str = "keys that one relay each states";

/// The characters of a value in a line of text or in the key of a chart; the table has it whole.
const LONGEST: usize = 40;

/// The value of an item of `by` in a line of text: a relay can state a long one, and an operator is a key.
fn value(by: CensusFact, item: &RelayCensus) -> String {
    let value = item.value.as_deref().unwrap_or(NO_VALUE);
    let person = (by == CensusFact::Operator).then(|| Person::of(value, None));
    match person.flatten() {
        Some(person) => person.short(),
        None => cut(&fmt::visible(value), LONGEST),
    }
}

fn items(doc: &RelayCensusDoc) -> &[RelayCensus] {
    doc.items.as_deref().unwrap_or_default()
}

fn day_of(item: &RelayCensus) -> Option<i64> {
    Date::parse_day(&item.day).map(Date::days)
}

fn periods(doc: &RelayCensusDoc) -> Periods<'_> {
    Periods {
        period: Period::Day,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &[],
        left_out: &[],
        none: MissingWord::NotMeasured.label(),
    }
}

impl Census {
    /// The document does not have every day of the request, or not from the first one on.
    fn goes_on(&self, doc: &RelayCensusDoc) -> bool {
        doc.page.next.is_some() || self.own.address.has("cursor")
    }

    fn other(&self) -> CensusScope {
        match self.ask.scope {
            CensusScope::Answered => CensusScope::Known,
            CensusScope::Known => CensusScope::Answered,
        }
    }

    /// Why no day of the request, from the first to the last of `span`, has a number.
    fn why_none(&self, doc: &RelayCensusDoc, (from, to): (i64, i64)) -> String {
        let cut = Date::parse_day(&doc.citation.cut.as_of).map_or(to, Date::days);
        let to = to.min(cut);
        if from > to {
            return periods(doc).why_none(&self.own, None, (from, to));
        }
        let what = match self.ask.by {
            CensusFact::All => "The census has no number",
            _ => "None has one",
        };
        match (fmt::day_said(from), fmt::day_said(to)) {
            (from, to) if from == to => format!("{what} on {to}."),
            (from, to) => format!("{what} from {from} to {to}."),
        }
    }

    /// The last day of the request on which the census counted, and the range of it alone, where `doc` can end before it:
    /// from the list of the days with no fact, which has one row for each.
    async fn last_counted(
        &self,
        visit: &Visit,
        doc: &RelayCensusDoc,
    ) -> Result<Option<(String, Range)>, ReadError> {
        let (from, to) = self.own.span(&doc.range, Period::Day);
        let cut = Date::parse_day(&doc.citation.cut.as_of).map_or(to, Date::days);
        let to = to.min(cut);
        let at = |day| When::parse(&fmt::day(day)).ok();
        let (Some(since), until) = (at(from.max(to - i64::from(MOST_DAYS))), at(to)) else {
            return Ok(None);
        };
        let ask = RelayCensusAsk {
            range: Range {
                since: Since::At(since),
                until,
            },
            by: CensusFact::All,
            ..self.ask.clone()
        };
        let days = stats::relay_census(visit.query(), &ask, all(), visit.budget()).await?;
        Ok(items(&days).last().and_then(|item| of_one(&item.day)))
    }

    /// The values of the last day, that of the most relays first.
    fn values<'a>(&self, read: &'a Read) -> impl Iterator<Item = &'a RelayCensus> {
        let last = read.last.as_ref();
        let of = last.and_then(|last| {
            let doc = match &last.values {
                Some(own) => own.as_ref().ok()?,
                None => &read.days,
            };
            Some((&last.day, doc))
        });
        of.into_iter()
            .flat_map(|(day, doc)| items(doc).iter().filter(move |item| item.day == *day))
    }

    fn over_time<'a>(&self, read: &'a Read) -> OverTime<'a> {
        let doc = &read.days;
        let all = items(doc);
        let days: BTreeSet<i64> = all.iter().filter_map(day_of).collect();
        let lines = if self.ask.by == CensusFact::All {
            let cells = |item: &RelayCensus| {
                let cells = [item.addresses, item.addresses_cdn].map(fmt::count);
                Some((day_of(item)?, cells.into()))
            };
            let value =
                |item: &RelayCensus| Some((day_of(item)?, Value::Whole(fmt::float(item.relays))));
            vec![Line {
                values: all.iter().filter_map(value).collect(),
                beside: all.iter().filter_map(cells).collect(),
                ..Line::default()
            }]
        } else {
            let line = |last: &RelayCensus| {
                let own = all.iter().filter(|item| item.value == last.value);
                let own: BTreeMap<i64, &RelayCensus> =
                    own.filter_map(|item| Some((day_of(item)?, item))).collect();
                // a day of the census on which no relay had the value is a 0
                let relays = |day: &i64| own.get(day).map_or(0, |item| item.relays);
                let cells = own
                    .iter()
                    .map(|(day, item)| (*day, vec![fmt::count(item.counted)]));
                Line {
                    name: value(self.ask.by, last),
                    values: days
                        .iter()
                        .map(|day| (*day, Value::Whole(fmt::float(relays(day)))))
                        .collect(),
                    beside: cells.collect(),
                    ..Line::default()
                }
            };
            self.values(read).take(LINES).map(line).collect()
        };
        let heads: &[&str] = match self.ask.by {
            CensusFact::All => &["addresses", "addresses behind a CDN"],
            _ => &["of"],
        };
        OverTime {
            periods: periods(doc),
            what: match self.ask.scope {
                CensusScope::Answered => "Relays that answered",
                CensusScope::Known => "Relays known",
            },
            unit: "relays",
            span: self.own.span(&doc.range, Period::Day),
            most_days: MOST_DAYS,
            lines,
            is_one_whole: true,
            is_compared: false,
            heads: heads.iter().map(|head| (*head).to_owned()).collect(),
        }
    }

    /// The relays of the last day, or those of its most common value.
    fn answer(&self, read: &Read) -> Option<Answered> {
        let last = read.last.as_ref()?;
        let day = said(&last.day);
        if let Some(Err(e)) = &last.values {
            return Some(failed(&format!("The relays of {day}"), e).into());
        }
        // a value has a name, but for the rest of the operators
        let named = self.values(read).find(|item| item.value.is_some());
        let Some(first) = named.or_else(|| self.values(read).next()) else {
            // the days before it have some
            let of_day = last.values.as_ref().and_then(|doc| doc.as_ref().ok());
            let (value, words) = match of_day.and_then(|doc| state::word("items", &doc.missing)) {
                Some(word) => (word.label(), format!("on {day}")),
                None => ("none", format!("of the relays has a value on {day}")),
            };
            let none = Answer {
                value: state::unknown(value),
                words: fmt::said(&format!("{words}: {}", name(self.ask.by))),
                ..Answer::default()
            };
            return (!items(&read.days).is_empty()).then(|| none.into());
        };
        let relays = fmt::things(first.relays, "relay");
        let answer = if self.ask.by == CensusFact::All {
            let words = match self.ask.scope {
                CensusScope::Answered => format!("{relays} answered a check on {day}"),
                CensusScope::Known => format!("{relays} known at the end of {day}"),
            };
            let beside = |n: u64| match (self.ask.scope, n) {
                (CensusScope::Answered, 1) => "was known at the end of that day",
                (CensusScope::Answered, _) => "were known at the end of that day",
                (CensusScope::Known, _) => "answered a check on that day",
            };
            let other = last.other.as_ref().and_then(|doc| doc.as_ref().ok());
            let other = other.and_then(|doc| items(doc).first());
            let addresses = match first.addresses {
                1 => "address outside a CDN",
                _ => "addresses outside a CDN",
            };
            let addresses = (fmt::number(first.addresses), addresses.to_owned());
            Answer {
                value: fmt::rounded(first.relays),
                exact: Some(fmt::number(first.relays)),
                words: fmt::said(&words),
                change: None,
                also: other
                    .map(|item| (fmt::number(item.relays), beside(item.relays).to_owned()))
                    .into_iter()
                    .chain([addresses])
                    .collect(),
            }
        } else {
            let share = first.share.map(|share| {
                let of = fmt::counted(first.counted, "relay");
                (
                    fmt::share(share),
                    format!("of the {of} of which it is known"),
                )
            });
            Answer {
                value: fmt::rounded(first.relays),
                exact: Some(fmt::number(first.relays)),
                words: fmt::said(&format!(
                    "{relays} on {day}: {} {}",
                    name(self.ask.by),
                    value(self.ask.by, first)
                )),
                change: None,
                also: share.into_iter().collect(),
            }
        };
        Some(answer.into())
    }

    /// Each value on the last day, and its relays on the first day of the request.
    fn each_value(&self, context: &Context, read: &Read) -> Option<Block> {
        const HEADS: [Head; 7] = [
            Head::Words("Value"),
            Head::Number("Relays"),
            Head::Number("Of"),
            Head::Number("Share"),
            Head::Number("Addresses"),
            Head::Number("Behind a CDN"),
            Head::Number("Relays at the start"),
        ];
        let last = read.last.as_ref()?;
        self.values(read).next()?;
        let all = items(&read.days);
        // the first day whole: a day after it is in the document too
        let first = all.first().filter(|first| {
            let is_whole = all.iter().any(|item| item.day != first.day);
            is_whole && first.day != last.day && !self.own.address.has("cursor")
        });
        let start = |item: &RelayCensus| {
            let first = first?;
            let of_day = all.iter().filter(|then| then.day == first.day);
            let then = of_day.clone().find(|then| then.value == item.value);
            Some(then.map_or(0, |then| then.relays))
        };
        let row = |item: &RelayCensus| {
            let share = item.share.map(fmt::share);
            let cells = [
                fmt::number(item.relays),
                fmt::number(item.counted),
                share.unwrap_or_else(|| state::unknown("–")),
                fmt::number(item.addresses),
                fmt::number(item.addresses_cdn),
            ];
            let cells = cells.into_iter().chain(start(item).map(fmt::number));
            let value = match item.value.as_deref() {
                Some(key) if self.ask.by == CensusFact::Operator => Cell::author(context, key),
                value => Cell::name(value.unwrap_or(NO_VALUE), None),
            };
            [value].into_iter().chain(cells.map(Cell::from)).collect()
        };
        let heads = if first.is_some() {
            &HEADS[..]
        } else {
            &HEADS[..6]
        };
        let first_rows = table::first(self.values(read).map(row).collect(), ROWS);
        let table = Table {
            what: "The relays of each value",
            heads,
            rows: first_rows.rows,
        };
        let mut lines = vec![table.into()];
        if first_rows.more > 0 {
            lines.push(rest_of("relays", context.json(self.of_day(&last.day))));
        }
        let mut head = format!("Each {} on {}", name(self.ask.by), said(&last.day));
        if let Some(first) = first {
            head = format!("{head}, and at the start on {}", said(&first.day));
        }
        Some(Block {
            id: "values",
            head,
            body: Body::Html(Html::of(&super::Lines { lines })),
            is_wide: true,
        })
    }

    /// The document of `day` alone.
    fn of_day(&self, day: &str) -> String {
        self.own.document(
            &["month", "limit", "cursor"],
            &[("since", day), ("until", day)],
        )
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let source = |of, read: Option<&RelayCensusDoc>, json: String| {
            let source =
                Source::new(&["bb.relay_census_day"], as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let document = self
            .own
            .document_after(read.earlier.as_ref(), &[], &[("limit", &*limit)]);
        let (from, to) = self.own.span(&read.days.range, Period::Day);
        let of_values = match self.ask.by {
            CensusFact::All => "",
            _ => "value, ",
        };
        let sql = format!(
            "SELECT day, {of_values}relays, counted, addresses, addresses_cdn\nFROM bb.relay_census_day\nWHERE scope = '{}' AND dim = '{}' AND day >= '{}' AND day <= '{}'\nORDER BY day, relays DESC",
            self.ask.scope.as_str(),
            self.ask.by.as_str(),
            fmt::day(from),
            fmt::day(to)
        );
        let mut sources = vec![Source {
            sql: Some(sql),
            ..source(CHART, Some(&read.days), document)
        }];
        if let Some(last) = &read.last {
            if let Some(values) = &last.values {
                let document = self.of_day(&last.day);
                sources.push(source(ANSWER, values.as_ref().ok(), document));
            }
            if let Some(other) = &last.other {
                let scope = [
                    ("since", &*last.day),
                    ("until", &*last.day),
                    ("scope", self.other().as_str()),
                ];
                let document = self.own.document(&["month", "limit", "cursor"], &scope);
                sources.push(source(BESIDE, other.as_ref().ok(), document));
            }
        }
        sources
    }
}
