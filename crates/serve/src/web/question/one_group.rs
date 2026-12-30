//! `/stats/one-group`: the events of each month that were seen on the relays of one host, one country or one software alone
//! (`bigbrotr.stats.one_group/1`). It says where they were seen, never that no other relay has them.

use bigbrotr_core::doc::{
    CollectionScope, Common, MissingWord, OneGroup, OneGroupDoc, OneGroupItem, Period,
};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, OneGroupAsk};

use super::author_volume::rest_of;
use super::count::Denominator;
use super::newest::{Newest, Room, newest};
use super::one_month::{ByMonth, if_counted, of_list};
use super::over_time::{Earlier, Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, months_failed};
use super::table::{self, Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question};
use crate::http::api::stats::one_group_of;
use crate::http::params::Params;
use crate::web::blocks::{ANSWER, Answer, CHART, Choice, Choices, Shown, Source, TABLE, failed};
use crate::web::chart::{Value, share_bar};
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::{fmt, relay, state};

/// The rows of the table of the groups, whose names strangers write; the document has them all.
const ROWS: usize = 50;

const HOW: [&str; 5] = [
    "An event is here when every relay on which this installation saw it has the same host, or the same address, AS, country, \
     network, operator or software: each is a count of its own, over the same events.",
    "The host and the network are in the URL of a relay. The address, its AS and its country are those of the newest check of \
     the census. The operator and the software are what the relays state in their document (NIP-11).",
    "Not known: the event is on one relay of which this is not known. Such a relay is a group of its own, and its events are \
     in the number.",
    "On one relay: the event was seen on exactly one relay, so it is in one group whatever the group is.",
    "The date is the one that the author wrote in the event (created_at). A month is counted after its end.",
];

pub(super) struct Alone {
    own: Own,
    ask: OneGroupAsk,
}

pub(super) struct Read {
    /// Each month, by what the relays have in common.
    months: OneGroupDoc,
    /// The months that have no room on the page.
    earlier: Option<Earlier>,
    month: Option<OfMonth>,
    scope: CollectionScope,
}

/// The month of the answer.
struct OfMonth {
    month: String,
    /// Its numbers, where `months` ends before it.
    total: Option<Result<OneGroupDoc, ReadError>>,
    /// The groups of the property that the request names.
    groups: Option<Result<OneGroupDoc, ReadError>>,
}

impl Asks for Alone {
    const NAME: &'static str = "one_group";
    const PATH: &'static str = "/stats/one-group";
    const NUMBERS: &'static str = "The events on the relays of one group";
    const GO_ON: [Go; 3] = [
        Go::Question("replication"),
        Go::Question("overlap"),
        Go::Question("relay_census"),
    ];
    type Read = Read;

    /// A month has a row for each property, and fewer rows would leave out that of the chart.
    fn least() -> u16 {
        u16::try_from(Common::EVERY.len()).unwrap_or_default()
    }

    fn of(own: Own, p: &mut Params) -> Alone {
        let ask = one_group_of(p);
        Alone { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let scope = q.collection().await?;
        let every = OneGroupAsk {
            by: None,
            ..self.ask.clone()
        };
        let paging = self.own.paging(all().limit);
        let read = |range| {
            let ask = OneGroupAsk {
                range,
                ..every.clone()
            };
            async move { stats::one_group(q, &ask, paging, budget).await }
        };
        let rows = Common::EVERY.len();
        let Newest {
            doc: months,
            earlier,
        } = newest(&self.own, self.ask.range, Room::of_months(rows), read).await?;
        let as_of = &months.citation.cut.as_of;
        let counted = |doc: &OneGroupDoc| doc.months().map(str::to_owned).collect();
        let month = self.own.month_of_answer(as_of, (&months, None), counted);
        let Some((month, range)) = month else {
            return Ok(Read {
                months,
                earlier,
                month: None,
                scope,
            });
        };
        let of_month = OneGroupAsk { range, ..every };
        let of_groups = OneGroupAsk {
            by: self.ask.by,
            ..of_month.clone()
        };
        // the line that cites the number is of its month alone: that of the groups, where the request names a property
        let is_apart = months.goes_on() || self.own.address.has("cursor") || self.ask.by.is_none();
        let read = |ask, is_read: bool| async move {
            match is_read {
                true => if_counted(stats::one_group(q, ask, all(), budget))
                    .await
                    .transpose(),
                false => None,
            }
        };
        let total = read(&of_month, is_apart);
        let groups = read(&of_groups, self.ask.by.is_some());
        let (total, groups) = visit.both(total, groups).await;
        Ok(Read {
            months,
            earlier,
            month: Some(OfMonth {
                month,
                total,
                groups,
            }),
            scope,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let to = |by: &str| own.to(&["cursor"], &[("by", by)]);
        let every = Choice {
            text: "each of them".to_owned(),
            href: to(""),
            is_here: self.ask.by.is_none(),
        };
        let one = Common::EVERY.map(|by| Choice {
            text: words(by).name.to_owned(),
            href: to(by.as_str()),
            is_here: self.ask.by == Some(by),
        });
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("In common", [every].into_iter().chain(one).collect()),
                ],
            },
            fields: own.time_fields(false),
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
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            answer: self.answer(read),
            nothing: Some(periods(doc).nothing(
                "No event was seen on a relay".to_owned(),
                &self.own,
                None,
                span,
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
            let line = "Seen on: a relay outside this installation can hold these events too";
            question.under.push(Html::text(line));
        }
        if let Some(of) = &read.month {
            let coverage = of.total.as_ref().and_then(|doc| doc.as_ref().ok());
            let doc = coverage.unwrap_or(doc);
            let has_number = doc.months().any(|month| *month == of.month);
            let line = Denominator::of(&doc.coverage, &of.month, has_number);
            question.under.extend(line.map(|line| line.line(context)));
            question.parts.extend(self.each(context, read, of));
        }
        (question, counted)
    }
}

/// What the relays of a group have in common, in the words of the page.
struct Words {
    name: &'static str,
    /// Where the events were seen.
    only: &'static str,
    /// What the chart shows, and its unit.
    what: &'static str,
    unit: &'static str,
    head: &'static str,
}

fn words(by: Common) -> Words {
    let of = |name, only, what, unit, head| Words {
        name,
        only,
        what,
        unit,
        head,
    };
    match by {
        Common::Host => of(
            "host",
            "on one host only",
            "Events on one host only",
            "% on one host",
            "Host",
        ),
        Common::Address => of(
            "address",
            "on one address only",
            "Events on one address only",
            "% on one address",
            "Address",
        ),
        Common::Asn => of(
            "AS",
            "in one AS only",
            "Events in one AS only",
            "% in one AS",
            "AS",
        ),
        Common::Country => of(
            "country",
            "in one country only",
            "Events in one country only",
            "% in one country",
            "Country",
        ),
        Common::Network => of(
            "network",
            "in one network only",
            "Events in one network only",
            "% in one network",
            "Network",
        ),
        Common::Operator => of(
            "stated operator",
            "on the relays of one stated operator only",
            "Events with one operator only",
            "% with one operator",
            "Stated operator",
        ),
        Common::Software => of(
            "stated software",
            "on the relays of one stated software only",
            "Events with one software only",
            "% with one software",
            "Stated software",
        ),
    }
}

fn counted(doc: &OneGroupDoc) -> impl Iterator<Item = &OneGroup> {
    let items = doc.items.iter().flat_map(|items| items.iter());
    items.filter_map(|item| match item {
        OneGroupItem::Counted(item) => Some(item),
        OneGroupItem::NotRecorded(_) => None,
    })
}

fn month_of(item: &OneGroupItem) -> &str {
    match item {
        OneGroupItem::Counted(item) => &item.month,
        OneGroupItem::NotRecorded(item) => &item.month,
    }
}

fn periods(doc: &OneGroupDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: Some(&doc.coverage),
        failed: months_failed(&doc.complete),
        is_after_end: true,
        skipped: &[],
        left_out: &[],
        none: "no event seen",
    }
}

/// The five numbers of an item, or their word.
fn cells(item: &OneGroup) -> [Html; 5] {
    let of = |shown: Option<Html>, path: &str| state::value(shown, path, &item.missing);
    [
        of(item.events.map(fmt::number), "events"),
        of(item.share.map(fmt::share), "share"),
        of(item.notes.map(fmt::number), "notes"),
        fmt::number(item.on_one_relay),
        fmt::number(item.not_known),
    ]
}

impl Alone {
    /// The property of the large number and of the chart.
    fn by(&self) -> Common {
        self.ask.by.unwrap_or(Common::Host)
    }

    /// `last`: a month that the next page has whole.
    fn over_time<'a>(&self, doc: &'a OneGroupDoc, last: Option<&str>) -> OverTime<'a> {
        let periods = periods(doc);
        let of = words(self.by());
        let is_shown = |month: &str| Some(month) != last;
        let own = || counted(doc).filter(|item| item.by == self.by() && is_shown(&item.month));
        let value = |item: &OneGroup| {
            let value = match item.share {
                Some(share) => periods.state_of_month(&item.month).drawn(share * 100.0),
                None if item.of_events == 0 => Value::None(periods.none),
                None => Value::None(MissingWord::NotMeasured.label()),
            };
            Some((fmt::first_of(&item.month)?, value))
        };
        let beside = |item: &OneGroup| {
            let events = item.events.map(fmt::count).unwrap_or_default();
            let others = [item.of_events, item.on_one_relay, item.not_known].map(fmt::count);
            let cells = [events].into_iter().chain(others).collect();
            Some((fmt::first_of(&item.month)?, cells))
        };
        let items = doc.items.iter().flat_map(|items| items.iter());
        let off = items.filter_map(|item| match item {
            OneGroupItem::NotRecorded(item) if is_shown(&item.month) => {
                let word = MissingWord::NotRecorded.label();
                Some((fmt::first_of(&item.month)?, Value::None(word)))
            }
            _ => None,
        });
        let mut values: Vec<(i64, Value)> = own().filter_map(value).chain(off).collect();
        values.sort_by_key(|(day, _)| *day);
        OverTime {
            periods,
            what: of.what,
            unit: of.unit,
            span: self.own.span(&doc.range, Period::Month),
            most_days: MOST_DAYS,
            lines: vec![Line {
                values,
                beside: own().filter_map(beside).collect(),
                ..Line::default()
            }],
            is_one_whole: false,
            against: None,
            heads: ["events", "of events", "on one relay", "not known"]
                .map(str::to_owned)
                .into(),
        }
    }

    /// The numbers of the month by each property.
    fn of_month<'a>(read: &'a Read, of: &'a OfMonth) -> Result<Vec<&'a OneGroup>, &'a ReadError> {
        let doc = match &of.total {
            Some(own) => own.as_ref()?,
            None => &read.months,
        };
        Ok(counted(doc).filter(|item| item.month == of.month).collect())
    }

    fn answer(&self, read: &Read) -> Option<Answered> {
        let of = read.month.as_ref()?;
        let month = month_said(&of.month);
        let items = match Self::of_month(read, of) {
            Ok(items) => items,
            Err(e) => return Some(failed(Some(&format!("The events of {month}")), e).into()),
        };
        let item = items.into_iter().find(|item| item.by == self.by())?;
        let words = words(self.by());
        let of_events = fmt::counted(item.of_events, "event");
        let answer = match (item.events, item.share) {
            (Some(events), share) => Answer {
                value: Shown::Count(events),
                words: fmt::said(&format!(
                    "{} of {month} seen {}",
                    fmt::things(events, "event"),
                    words.only
                )),
                change: None,
                also: share
                    .map(|share| {
                        let of = format!("of the {of_events} of the month that a relay had");
                        (fmt::share(share), of)
                    })
                    .into_iter()
                    .chain([(
                        fmt::number(item.on_one_relay),
                        "of them on one relay only".to_owned(),
                    )])
                    .collect(),
            },
            (None, _) => Answer {
                value: Shown::Words(state::value(None, "events", &item.missing)),
                words: fmt::said(&format!(
                    "the {} of no relay was known when the {of_events} of {month} were counted",
                    words.name
                )),
                ..Answer::default()
            },
        };
        Some(answer.into())
    }

    /// Each property of the month, or the groups of the one of the request.
    fn each(&self, context: &Context, read: &Read, of: &OfMonth) -> Option<Block> {
        let month = month_said(&of.month);
        let head = match self.ask.by {
            None => format!("What the relays have in common, {month}"),
            Some(by) => format!("Each {}, {month}", words(by).name),
        };
        let block = |html| {
            Some(Block {
                id: "groups",
                head: head.clone(),
                body: Body::Html(html),
                is_wide: true,
            })
        };
        let first = self.ask.by.map_or("In common", |by| words(by).head);
        let heads = [
            Head::Words(first),
            Head::Number("Events"),
            Head::Number("Share"),
            Head::Bar,
            Head::Number("Notes"),
            Head::Number("On one relay"),
            Head::Number("Not known"),
        ];
        let row = |(name, item): (Cell, &OneGroup)| {
            let [events, share, notes, on_one, unknown] = cells(item);
            let bar = item.share.map(share_bar).unwrap_or_default();
            let cells = [events, share, bar, notes, on_one, unknown].map(Cell::from);
            [name].into_iter().chain(cells).collect()
        };
        let (rows, more): (Vec<Vec<Cell>>, _) = match (&of.groups, self.ask.by) {
            (Some(Err(e)), _) => return block(failed(None, e)),
            (Some(Ok(doc)), Some(by)) => {
                // the answer says that the property is not known
                doc.items.as_ref()?;
                let named = counted(doc).map(|item| (group(context, item), item));
                let first = table::first(named.map(row).collect(), ROWS);
                let document = || self.own.of_month(&of.month, &[("by", by.as_str())]);
                (first.rows, (first.more > 0).then(document))
            }
            (None, Some(_)) => return None,
            (_, None) => {
                let items = Self::of_month(read, of).ok()?;
                let named = items.into_iter().map(|item| {
                    let href = self.own.to(&["cursor"], &[("by", item.by.as_str())]);
                    (Cell::name(words(item.by).name, Some(href)), item)
                });
                (named.map(row).collect(), None)
            }
        };
        if rows.is_empty() {
            return None;
        }
        let table = Table {
            what: &head,
            heads: &heads,
            rows,
        };
        let more = more.map(|document| rest_of("events", context.json(document)));
        let lines = [Html::from(table)].into_iter().chain(more).collect();
        block(Html::of(&super::Lines { lines }))
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.holder_month", "bb.coverage_month"];
        let source = |of, read: Option<&OneGroupDoc>, json: String| {
            let source = Source::new(&views, as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let limit = self.own.limit(all().limit).to_string();
        let document =
            self.own
                .document_after(read.earlier.as_ref(), &["by"], &[("limit", &*limit)]);
        let (from, to) = self.own.span(&read.months.range, Period::Month);
        let dim = self.by().as_str();
        let sql = format!(
            "SELECT month, sum(events) AS events, sum(on_one_relay) AS on_one_relay\nFROM bb.holder_month\nWHERE dim = 'no_other_{dim}' AND month >= '{}' AND month <= '{}'\nGROUP BY month\nORDER BY month",
            fmt::day(from),
            fmt::day(to)
        );
        let mut sources = vec![Source {
            sql: Some(sql),
            ..source(CHART, Some(&read.months), document)
        }];
        if let Some(of) = &read.month {
            if let Some(total) = &of.total {
                let document = self.own.of_month(&of.month, &[("by", "")]);
                sources.push(source(ANSWER, total.as_ref().ok(), document));
            }
            if let (Some(groups), Some(by)) = (&of.groups, self.ask.by) {
                let sql = format!(
                    "SELECT key, events, notes, on_one_relay\nFROM bb.holder_month\nWHERE dim = 'no_other_{dim}' AND month = '{}-01'\nORDER BY events DESC, key",
                    of.month
                );
                let document = self.own.of_month(&of.month, &[("by", by.as_str())]);
                let part = if of.total.is_some() { TABLE } else { ANSWER };
                sources.push(Source {
                    sql: Some(sql),
                    ..source(part, groups.as_ref().ok(), document)
                });
            }
        }
        sources
    }
}

/// The name of a group; that of a relay of which the property is not known is its URL. A relay can state the URL of another
/// one as its software, so the name alone does not say which of them it is.
fn group(context: &Context, item: &OneGroup) -> Cell {
    let name = item.name.as_deref().unwrap_or_default();
    if item.not_known > 0 {
        relay::link(context, name).into()
    } else if item.by == Common::Operator {
        Cell::author(context, name)
    } else {
        Cell::name(name, None)
    }
}
