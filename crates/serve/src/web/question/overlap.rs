//! `/stats/overlap`: which relays hold the same events (`bigbrotr.stats.overlap/1`): the largest relays of a month against
//! each other, the relays that share the most events with one of them, and the relays with one content. With `relay_a` and
//! `relay_b` it is one pair, month by month.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{CollectionScope, Form, OverlapDoc, OverlapPair, Period};
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, OverlapAsk, Sort};

use super::one_month::{ByMonth, Found, found, months_of, of_list};
use super::over_time::{Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, months_failed, not_recorded};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Question, Recipe};
use crate::http::api::stats::overlap_of;
use crate::http::params::Params;
use crate::web::blocks::{Answer, CHART, Choice, Choices, Source, TABLE, failed};
use crate::web::chart::{self, Compared, Frame, Rank, Ranking, Value, Whole};
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::page::Place;
use crate::web::{relay, state};

/// The relays of the matrix, and those that a list has for one relay (docs/spec/web.md#stats, "The pages").
const LARGEST: u16 = 30;
const FIRST: u16 = 5;
/// What a link to the pairs of one relay leaves out.
const ALONE: [&str; 2] = ["cursor", "largest"];
/// The pairs of the table.
const PAIRS: u16 = 20;
/// The groups of relays that a page names, and the relays of each.
const GROUPS: usize = 20;
const NAMED: usize = 12;

const HOW: [&str; 4] = [
    "A pair of relays is compared by the events that this installation saw on both, in the month that the author wrote in the \
     event (created_at). A share is of the events of one of the two, so a pair has two of them. A month is counted after its \
     end, for the 1,000 relays with the most events of it.",
    "Two relays are one content when each has almost every event of the other and they share enough of them: the two numbers \
     are in the form, and another number changes the groups of this page alone.",
    "One way is not enough: a small relay whose authors also write to a large one is inside it, and nobody copied anything.",
    "A relay whose past was read in part looks smaller than it is, so read a pair beside the coverage of both.",
];

pub(super) struct Pairs {
    own: Own,
    ask: OverlapAsk,
}

pub(super) struct Read {
    /// The pairs with the most shared events, or the months of the one pair.
    pairs: Found<OverlapDoc>,
    /// The largest relays against each other; none for one relay or one pair.
    largest: Option<Result<OverlapDoc, ReadError>>,
    /// The relays that share the most events with one relay.
    of_one: Option<Result<OverlapDoc, ReadError>>,
    scope: CollectionScope,
}

impl Asks for Pairs {
    const NAME: &'static str = "overlap";
    const PATH: &'static str = "/stats/overlap";
    const NUMBERS: &'static str = "The events that two relays share";
    const GO_ON: [Go; 3] = [
        Go::Question("replication"),
        Go::Question("relay_reach"),
        Go::Place(Place::Relays),
    ];
    type Read = Read;

    fn rows(&self) -> u16 {
        match self.ask.pair {
            Some(_) => all().limit,
            None => PAIRS,
        }
    }

    fn of(own: Own, p: &mut Params) -> Pairs {
        let ask = overlap_of(p);
        Pairs { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let scope = q.collection().await?;
        let paging = self.own.paging(self.rows());
        if self.ask.pair.is_some() {
            let read = |range, is_one: bool| {
                let ask = OverlapAsk {
                    range,
                    ..self.ask.clone()
                };
                // the month of the answer is on no later page
                let paging = if is_one { all() } else { paging };
                async move { stats::overlap(q, &ask, paging, budget).await }
            };
            return Ok(Read {
                pairs: months_of(&self.own, self.ask.range, 1, read).await?,
                largest: None,
                of_one: None,
                scope,
            });
        }
        let read = |range, is_one: bool| {
            let sort = if is_one { Sort::Events } else { Sort::Start };
            let ask = OverlapAsk {
                range,
                sort,
                ..self.ask.clone()
            };
            async move { stats::overlap(q, &ask, paging, budget).await }
        };
        let pairs = found(visit, &self.own, self.ask.range, read).await?;
        let Some((_, range)) = pairs.month.as_deref().and_then(super::own::of_one) else {
            return Ok(Read {
                pairs,
                largest: None,
                of_one: None,
                scope,
            });
        };
        let of_month = OverlapAsk {
            range,
            relay: None,
            largest: None,
            sort: Sort::Start,
            ..self.ask.clone()
        };
        let largest = OverlapAsk {
            largest: Some(LARGEST),
            ..of_month.clone()
        };
        let (largest, one) = if let Some(url) = &self.ask.relay {
            (None, Some(url.clone()))
        } else {
            let largest = stats::overlap(q, &largest, all(), budget).await;
            // with no relay asked for, the one with the most events
            let one = largest.as_ref().ok();
            let one = one.and_then(|doc| relay::whole(relays(doc).first()?.0));
            (Some(largest), one)
        };
        let of_one = match one {
            Some(url) => {
                let ask = OverlapAsk {
                    relay: Some(url),
                    sort: Sort::Events,
                    ..of_month
                };
                let first = stats::Paging {
                    limit: FIRST,
                    after: None,
                };
                Some(stats::overlap(q, &ask, first, budget).await)
            }
            None => None,
        };
        Ok(Read {
            pairs,
            largest,
            of_one,
            scope,
        })
    }

    fn question(&self) -> Question {
        self.question_of(None)
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let (doc, month) = (&read.pairs.doc, read.pairs.month.as_deref());
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            nothing: Some(self.nothing(doc, span)),
            silent: state::word("items", &doc.missing),
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            earlier: read.pairs.earlier.clone(),
            ..self.question_of(month)
        };
        question.under.extend(of_list(&read.scope));
        if self.ask.pair.is_some() {
            self.of_pair(&mut question, &counted, &read.pairs);
            return (question, counted);
        }
        question.next = self.own.next_of(month, doc.page.next.as_deref());
        question.what = Some("list of the pairs");
        question.answer = match &self.ask.relay {
            // the first pair of a later page is no answer, and the page is there all the same
            Some(_) if self.own.page.after().is_some() => Some(Html::default().into()),
            Some(_) => items(doc).first().map(of_the_first),
            None => answer(doc),
        };
        if let (Some(month), Some(largest)) = (month, &read.largest) {
            match largest {
                Ok(largest) => question.chart = matrix(month, largest),
                Err(e) => question.notices.push(failed(Some("The largest relays"), e)),
            }
        }
        if let Some(of_one) = &read.of_one {
            question.parts.extend(self.of_one(of_one));
        }
        question.parts.extend(self.table(month, doc));
        question.parts.extend(self.groups(doc));
        (question, counted)
    }
}

fn periods(doc: &OverlapDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: true,
        skipped: &[],
        left_out: &[],
        none: "not among the 1,000 largest",
    }
}

fn items(doc: &OverlapDoc) -> &[OverlapPair] {
    doc.items.as_deref().unwrap_or_default()
}

/// A relay by its name and its events of the month: two relays of one host whose paths are hidden have one name
/// (docs/spec/api.md#access), and the number tells them apart.
type Relay<'a> = (&'a str, u64);

/// The two relays of a pair.
fn both(pair: &OverlapPair) -> [Relay<'_>; 2] {
    [
        (&pair.relay_a, pair.events_a),
        (&pair.relay_b, pair.events_b),
    ]
}

/// The relays of `doc` with their events, the one with the most first.
fn relays(doc: &OverlapDoc) -> Vec<Relay<'_>> {
    let mut of: Vec<Relay<'_>> = items(doc).iter().flat_map(both).collect();
    of.sort_unstable_by_key(|(url, events)| (std::cmp::Reverse(*events), *url));
    of.dedup();
    of
}

/// The host and the path of a relay: beside each other the schemes say nothing.
fn short(url: &str) -> &str {
    url.strip_prefix("wss://").unwrap_or(url)
}

/// The number of contents of the month, the relays with one content counted once.
fn answer(doc: &OverlapDoc) -> Option<Answered> {
    let of = doc.groups.months.first()?;
    let count = |n: usize| u64::try_from(n).unwrap_or_default();
    let joined = count(of.joined.len());
    let in_groups: u64 = of.joined.iter().map(|group| count(group.len())).sum();
    let relays = (of.distinct_content_groups + in_groups).saturating_sub(joined);
    let answer = Answer {
        value: fmt::number(of.distinct_content_groups).into(),
        words: fmt::said(&format!(
            "different contents on the {} with the most events of {}",
            fmt::counted(relays, "relay"),
            month_said(&of.month)
        )),
        change: None,
        also: vec![(
            fmt::number(joined),
            format!(
                "{} of relays with one content, {} in all",
                fmt::things(joined, "group"),
                fmt::counted(in_groups, "relay")
            ),
        )],
    };
    Some(answer.into())
}

/// What one relay shares with the one that has the most of its events: the first pair of its list.
fn of_the_first(pair: &OverlapPair) -> Answered {
    let (a, b) = (short(&pair.relay_a), short(&pair.relay_b));
    let answer = Answer {
        value: fmt::share(pair.a_in_b).into(),
        words: fmt::said(&format!(
            "of the {} of {} of {} were also on {}: no other relay had more of them",
            fmt::counted(pair.events_a, "event"),
            month_said(&pair.month),
            fmt::visible(a),
            fmt::visible(b)
        )),
        change: None,
        also: vec![(
            fmt::number(pair.shared),
            format!("{} on both", fmt::things(pair.shared, "event")),
        )],
    };
    answer.into()
}

/// The largest relays against each other.
fn matrix(month: &str, doc: &OverlapDoc) -> Option<chart::Chart> {
    let relays = relays(doc);
    if relays.is_empty() {
        return None;
    }
    let mut shares: BTreeMap<[Relay<'_>; 2], f64> = BTreeMap::new();
    for pair in items(doc) {
        let [a, b] = both(pair);
        shares.insert([a, b], pair.a_in_b);
        shares.insert([b, a], pair.b_in_a);
    }
    let lines: Vec<chart::Line> = relays
        .iter()
        .map(|row| {
            // a pair that shares no event has no item
            let share =
                |column: Relay<'_>| shares.get(&[*row, column]).copied().unwrap_or_default();
            let shares = relays
                .iter()
                .map(|column| (column != row).then(|| share(*column)));
            chart::Line {
                name: short(row.0).to_owned(),
                value: row.1,
                shares: shares.collect(),
            }
        })
        .collect();
    let month = month_said(month);
    // one that shares no event with the others has no pair, so it is not here
    let what = format!("The largest relays of {month} that share events, against each other");
    let frame = Frame {
        id: "matrix",
        what: &what,
        is_narrow: false,
    };
    let key = format!(
        "Of the events of {month} on the relay at the left, the share that was also on the relay of the column, in %:"
    );
    Some(chart::matrix(&frame, ("events", &key), &lines))
}

impl Pairs {
    /// What stands in the place of an answer where the document has no pair.
    fn nothing(&self, doc: &OverlapDoc, span: (i64, i64)) -> (String, String) {
        let lead = match self.ask.relay {
            Some(_) if !doc.not_stored.is_empty() => {
                return (
                    "The pairs of this relay are not counted".to_owned(),
                    "It is not among the 1,000 relays with the most events of the month, and to count them now is too \
                     much for one request."
                        .to_owned(),
                );
            }
            Some(_) => "The relay shares no event with another one",
            None => "No two relays share an event",
        };
        periods(doc).nothing(lead.to_owned(), &self.own, None, span)
    }

    fn question_of(&self, month: Option<&str>) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(false);
        fields.extend([
            own.field(
                "group_containment",
                "Counted as one content from this share on, seen from both relays",
                "0.99",
            ),
            own.field(
                "group_min_shared",
                "And from so many shared events on",
                "10000",
            ),
            own.field("relay", "Only the pairs of the relay", "wss://nos.lol"),
            own.field("largest", "Only the pairs of so many largest relays", "30"),
            own.field("relay_a", "One pair: the relay", "wss://relay.damus.io"),
            own.field("relay_b", "One pair: with the relay", "wss://nos.lol"),
        ]);
        let groups = if self.ask.pair.is_some() {
            let every = Choice {
                text: "every pair".to_owned(),
                href: own.to(&["relay_a", "relay_b", "cursor", "since", "until"], &[]),
                is_here: false,
            };
            let one = Choice {
                text: "this pair".to_owned(),
                href: own.to(&["cursor"], &[]),
                is_here: true,
            };
            vec![
                ("Period", own.spans(Period::Month)),
                ("Pairs", vec![every, one]),
            ]
        } else {
            let mut groups = vec![("Month", own.months(month))];
            if let Some(url) = own.given("relay") {
                let every = Choice {
                    text: "every relay".to_owned(),
                    href: own.to(&["relay", "cursor"], &[]),
                    is_here: false,
                };
                let one = Choice {
                    text: fmt::visible(url),
                    href: own.to(&["cursor"], &[]),
                    is_here: true,
                };
                groups.push(("Relays", vec![every, one]));
            }
            groups
        };
        Question {
            choices: Choices { groups },
            fields,
            ..Question::default()
        }
    }

    /// The five relays that have the most of the events of one relay.
    fn of_one(&self, of_one: &Result<OverlapDoc, ReadError>) -> Option<Block> {
        let block = |head, html| Block {
            id: "one",
            head,
            body: Body::Html(html),
            is_wide: false,
        };
        let doc = match of_one {
            Ok(doc) => doc,
            Err(e) => {
                let head = "Where else the events of one relay are".to_owned();
                return Some(block(head, failed(None, e)));
            }
        };
        let first = items(doc).first()?;
        let links: Vec<Option<String>> = items(doc)
            .iter()
            .map(|pair| {
                relay::whole(&pair.relay_b)
                    .map(|_| self.own.to(&ALONE, &[("relay", &pair.relay_b)]))
            })
            .collect();
        let rows: Vec<Rank<'_>> = items(doc)
            .iter()
            .zip(&links)
            .map(|(pair, link)| Rank {
                name: short(&pair.relay_b),
                link: link.as_deref(),
                counted: None,
                value: pair.shared,
                before: None,
            })
            .collect();
        let ranking = Ranking {
            things: "Also on",
            unit: "Shared events",
            whole: Whole::Overlap(first.events_a),
            rows: rows.len(),
            compared: Compared::Nothing,
        };
        let of = short(&first.relay_a);
        let what = format!("The relays with the most events of {of}");
        let frame = Frame {
            id: "one",
            what: &what,
            is_narrow: true,
        };
        let under = format!(
            "The share is of the {} of {of} in {}.",
            fmt::counted(first.events_a, "event"),
            month_said(&first.month)
        );
        let under = Html::of(&Under { text: &under });
        let lines = vec![chart::ranked(&frame, &ranking, &rows).figure, under];
        let head = format!("Where else the events of {} are", fmt::visible(of));
        Some(block(head, Html::of(&super::Lines { lines })))
    }

    /// The pairs with the most shared events, and what the two shares of each say.
    fn table(&self, month: Option<&str>, doc: &OverlapDoc) -> Option<Block> {
        const HEADS: [Head; 7] = [
            Head::Words("Relay A"),
            Head::Words("Relay B"),
            Head::Number("Shared events"),
            Head::Number("A also on B"),
            Head::Number("B also on A"),
            Head::Number("Of either, on both"),
            Head::Words("In words"),
        ];
        if items(doc).is_empty() {
            return None;
        }
        let relay = |url: &str| -> Cell {
            relay::to(url, || self.own.to(&ALONE, &[("relay", url)])).into()
        };
        let row = |pair: &OverlapPair| {
            vec![
                relay(&pair.relay_a),
                relay(&pair.relay_b),
                fmt::number(pair.shared).into(),
                fmt::share(pair.a_in_b).into(),
                fmt::share(pair.b_in_a).into(),
                fmt::share(pair.jaccard).into(),
                Cell::name(so(doc, pair), None),
            ]
        };
        let month = month_said(month.unwrap_or_default());
        let table = Table {
            what: "The pairs of relays",
            heads: &HEADS,
            rows: items(doc).iter().map(row).collect(),
        };
        Some(Block {
            id: "pairs",
            head: format!("The pairs that share the most events, {month}"),
            body: Body::Html(table.into()),
            is_wide: true,
        })
    }

    /// The groups of two relays or more with one content.
    fn groups(&self, doc: &OverlapDoc) -> Option<Block> {
        #[derive(askama::Template)]
        #[template(
            source = r#"<ul class="plain">{% for group in groups %}<li>{% for relay in group.relays %}{{ relay }}{% if !loop.last %}, {% endif %}{% endfor %}{% if group.more > 0 %} and <span class="d">{{ group.more }}</span> more{% endif %}</li>{% endfor %}</ul>{% if more > 0 %}<p class="more"><span class="d">{{ more }}</span> more groups are in the document.</p>{% endif %}"#,
            ext = "html"
        )]
        struct Groups {
            groups: Vec<Group>,
            more: usize,
        }
        struct Group {
            relays: Vec<Html>,
            more: usize,
        }
        let of = doc.groups.months.first()?;
        let params = &doc.groups;
        // a relay has the address that it is counted by
        let first = items(doc).first();
        let relay = self.ask.relay.as_ref();
        let relay = relay.map(|url| first.map_or(url.as_str(), |pair| &pair.relay_a));
        let is_of = |group: &&Vec<String>| relay.is_none_or(|url| group.iter().any(|of| of == url));
        let joined: Vec<&Vec<String>> = of.joined.iter().filter(is_of).collect();
        let (head, none) = match relay {
            None => (
                "Relays with one content",
                "No two relays of the month have one content by the two numbers of the form.",
            ),
            Some(_) => (
                "Relays with the same content as this one",
                "No other relay of the month has the content of this one by the two numbers of the form.",
            ),
        };
        let html = if joined.is_empty() {
            Html::of(&Under { text: none })
        } else {
            let group = |relays: &&Vec<String>| Group {
                relays: relays
                    .iter()
                    .take(NAMED)
                    .map(|url| relay::name(url))
                    .collect(),
                more: relays.len().saturating_sub(NAMED),
            };
            Html::of(&Groups {
                groups: joined.iter().take(GROUPS).map(group).collect(),
                more: joined.len().saturating_sub(GROUPS),
            })
        };
        let rule = format!(
            "Each has {} % or more of the events of the other, and {} or more are on both.",
            fmt::percent(params.group_containment).unwrap_or_default(),
            fmt::count(params.group_min_shared)
        );
        let lines = vec![html, Html::of(&Under { text: &rule })];
        Some(Block {
            id: "groups",
            head: head.to_owned(),
            body: Body::Html(Html::of(&super::Lines { lines })),
            is_wide: false,
        })
    }

    /// One pair, month by month: the two shares as two lines on one scale.
    fn of_pair(&self, question: &mut Question, counted: &Counted<'_>, found: &Found<OverlapDoc>) {
        let (doc, month) = (&found.doc, found.month.as_deref());
        let Some((a, b)) = &self.ask.pair else {
            return;
        };
        let (a, b) = (fmt::visible(a.as_str()), fmt::visible(b.as_str()));
        question.facts.push(Html::text(&format!("A: {a}")));
        question.facts.push(Html::text(&format!("B: {b}")));
        let mut own = items(found.of_answer()).iter();
        let own = own.find(|pair| Some(&*pair.month) == month);
        question.answer = own.map(|pair| {
            let answer = Answer {
                value: fmt::share(pair.a_in_b).into(),
                words: fmt::said(&format!(
                    "of the events of A of {} were also on B",
                    month_said(&pair.month)
                )),
                change: None,
                also: vec![
                    (
                        fmt::share(pair.b_in_a),
                        "of the events of B were also on A".to_owned(),
                    ),
                    (
                        fmt::number(pair.shared),
                        format!("{} on both", fmt::things(pair.shared, "event")),
                    ),
                ],
            };
            answer.into()
        });
        if !doc.not_stored.is_empty() {
            let of = Html::of(&Recipe {
                what: "A month has no number here where A or B is not among the 1,000 relays with the most events of it. \
                       The pair from the record",
                n: 13,
            });
            question.under.push(of);
            question.nothing = Some((
                "No month of this pair is counted".to_owned(),
                "A or B is not among the 1,000 relays with the most events of the month."
                    .to_owned(),
            ));
        }
        if question.silent.is_some() {
            return;
        }
        let span = self.own.span(&doc.range, Period::Month);
        let of_page = (None, doc.goes_on());
        let off = not_recorded(&self.own, &doc.not_recorded, span, of_page, doc.months());
        let line = |name: &str, share: &dyn Fn(&OverlapPair) -> f64| {
            let of = items(doc).iter();
            let of = of.filter_map(|pair| {
                let state = periods(doc).state_of_month(&pair.month);
                Some((
                    fmt::first_of(&pair.month)?,
                    state.drawn(percent(share(pair))),
                ))
            });
            let mut values: Vec<(i64, Value)> = of.chain(off.iter().cloned()).collect();
            values.sort_by_key(|(day, _)| *day);
            Line {
                name: name.to_owned(),
                values,
                ..Line::default()
            }
        };
        let over_time = OverTime {
            periods: periods(doc),
            what: "Events on both relays",
            unit: "% on both",
            span,
            most_days: MOST_DAYS,
            lines: vec![
                line("A also on B", &|pair| pair.a_in_b),
                line("B also on A", &|pair| pair.b_in_a),
            ],
            is_one_whole: true,
            against: None,
            heads: Vec::new(),
        };
        let next = doc.page.next.as_deref();
        let next = next.map(|next| self.own.to(&[], &[("cursor", next)]));
        question.draw(over_time, counted, next);
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let source = |of, read: Option<&OverlapDoc>, json: String| {
            let source = Source::new(&["bb.overlap"], as_of_ms).of_list(context.json(json));
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let pairs = Some(&read.pairs.doc);
        let limit = self.own.limit(self.rows()).to_string();
        let Some(month) = read
            .pairs
            .month
            .as_deref()
            .filter(|_| self.ask.pair.is_none())
        else {
            let earlier = read.pairs.earlier.as_ref();
            let document = self.own.document_after(earlier, &[], &[("limit", &*limit)]);
            return vec![source("", pairs, document)];
        };
        let of_month = |with: &[(&str, &str)]| {
            let with: Vec<(&str, &str)> = [("month", month)]
                .into_iter()
                .chain(with.iter().copied())
                .collect();
            self.own.document(&["since", "until"], &with)
        };
        // the view has each pair in both orders, and a relay by the address that it is counted by
        let of_relay = items(&read.pairs.doc).first();
        let which = match of_relay.filter(|_| self.ask.relay.is_some()) {
            Some(pair) => format!("relay_a = {}", fmt::sql_text(&pair.relay_a)),
            None => "relay_a < relay_b".to_owned(),
        };
        let sql = format!(
            "SELECT relay_a, relay_b, shared, a_in_b, b_in_a, jaccard\nFROM bb.overlap\nWHERE month = '{month}-01' AND {which}\nORDER BY shared DESC, relay_a, relay_b\nLIMIT {limit}"
        );
        // the statement has the first page of the list; the view has the stored pairs alone, and does not say which relays
        // are the largest: one that shares no event has no row
        let is_stored = items(&read.pairs.doc)
            .iter()
            .all(|pair| pair.form == Form::Table);
        let is_there = !self.own.address.has("cursor") && self.ask.largest.is_none() && is_stored;
        let document = of_month(&[("sort", "events"), ("limit", &*limit)]);
        let mut sources = vec![Source {
            sql: is_there.then_some(sql),
            ..source(TABLE, pairs, document)
        }];
        if let Some(doc) = &read.largest {
            let (largest, every) = (LARGEST.to_string(), all().limit.to_string());
            let with = [
                ("largest", &*largest),
                ("limit", &*every),
                ("relay", ""),
                ("cursor", ""),
                ("sort", ""),
            ];
            sources.push(source(CHART, doc.as_ref().ok(), of_month(&with)));
        }
        if let Some(Ok(doc)) = &read.of_one
            && let Some(first) = items(doc).first()
        {
            let of_first = FIRST.to_string();
            let with = [
                ("relay", &*first.relay_a),
                ("sort", "events"),
                ("limit", &*of_first),
                ("largest", ""),
                ("cursor", ""),
            ];
            sources.push(source("The largest shares", Some(doc), of_month(&with)));
        }
        sources
    }
}

/// `82.6`: a share in %, with the one decimal of every other share.
fn percent(share: f64) -> f64 {
    (share * 1_000.0).round() / 10.0
}

/// What the two shares of a pair say, by the numbers that the document has for its groups.
fn so(doc: &OverlapDoc, pair: &OverlapPair) -> &'static str {
    let least = doc.params.group_containment;
    match (pair.a_in_b >= least, pair.b_in_a >= least) {
        (true, true) if pair.shared >= doc.params.group_min_shared => "one content",
        (true, _) => "the events of A are also on B",
        (_, true) => "the events of B are also on A",
        _ => "neither is in the other",
    }
}

/// A line under a block.
#[derive(askama::Template)]
#[template(source = r#"<p class="denom">{{ fmt::said(text) }}</p>"#, ext = "html")]
struct Under<'a> {
    text: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::params::Page;
    use crate::web::address::Address;
    use crate::web::html;

    // Property: a relay whose pairs were not counted is not one that shares no event. Source of truth: `not_stored` of the
    // document, "of one relay when the direct count did not fit the budget".
    #[test]
    fn pairs_that_were_not_counted_are_not_none() {
        let doc = include_str!("../../../../core/tests/golden/stats.overlap-1.json");
        let mut doc: OverlapDoc = serde_json::from_str(doc).unwrap();
        doc.items = Some(Vec::new());
        let asked = Pairs {
            own: Own {
                path: Pairs::PATH,
                address: Address(Vec::new()),
                today: 20_797,
                page: Page::default(),
            },
            ask: OverlapAsk {
                relay: Some(bigbrotr_core::url::canonical("wss://nos.lol").unwrap()),
                ..OverlapAsk::default()
            },
        };
        let of_month = |not_stored: serde_json::Value| {
            let mut doc = doc.clone();
            doc.not_stored = serde_json::from_value(not_stored).unwrap();
            asked.nothing(&doc, (20_758, 20_787)).0
        };
        let month = serde_json::json!([{ "month": "2026-11", "recipe": 13 }]);
        assert_eq!(of_month(month), "The pairs of this relay are not counted");
        let none = "The relay shares no event with another one";
        assert_eq!(of_month(serde_json::json!([])), none);
    }

    // Property: two relays of one host whose paths a visitor does not see have one name and a row each, with their own events
    // and shares; a relay of two pairs has one row. Source of truth: the pairs written here.
    #[test]
    fn two_relays_with_one_name_have_two_rows() {
        let doc = include_str!("../../../../core/tests/golden/stats.overlap-1.json");
        let mut doc: OverlapDoc = serde_json::from_str(doc).unwrap();
        let one = items(&doc)[0].clone();
        let pair = |events_a: u32, shared: u32| {
            let share = |of: u32| f64::from(shared) / f64::from(of);
            OverlapPair {
                relay_a: "wss://hidden.example/…".to_owned(),
                relay_b: "wss://nos.lol".to_owned(),
                events_a: u64::from(events_a),
                events_b: 50,
                shared: u64::from(shared),
                a_in_b: share(events_a),
                b_in_a: share(50),
                ..one.clone()
            }
        };
        doc.items = Some(vec![pair(100, 10), pair(80, 40)]);
        let chart = matrix("2026-11", &doc).unwrap();
        let rows = chart.numbers.as_str().split("<tr>").skip(2);
        let rows: Vec<String> = rows
            .map(|row| {
                let cells = row
                    .split("</td>")
                    .map(|cell| html::read(&format!("{cell}</td>")));
                cells.collect::<Vec<_>>().join("|")
            })
            .collect();
        let starts = [
            "1 hidden.example/…|100||0|10|",
            "2 hidden.example/…|80|0||50|",
            "3 nos.lol|50|20|80||",
        ];
        assert_eq!(rows.len(), starts.len(), "{rows:?}");
        for (row, start) in rows.iter().zip(starts) {
            assert!(row.starts_with(start), "{row}");
        }
    }
}
