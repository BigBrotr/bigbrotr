//! `/stats/zaps`: the amounts that zap receipts state, by month, and by receiver, zapped event or stated sender when the
//! request asks for them (`bigbrotr.stats.zaps/1`). A receipt is a claim of its publisher: the page says so, and who signed
//! most of them, before the first amount.

use std::collections::{BTreeMap, BTreeSet};

use askama::Template;
use bigbrotr_core::doc::{MissingWord, Period, ZapClass, ZapTarget, Zaps, ZapsDoc, sats};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::stats::{self, Zapped, ZapsAsk, insert_day};

use super::over_time::{Line, MOST_DAYS, NEWEST, OverTime, json_of, newest};
use super::own::{Own, whole_of};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table};
use super::{Answered, Asks, Block, Body, Counted, Lines, Question};
use crate::http::api::stats::range;
use crate::http::params::{self, Params};
use crate::web::blocks::{Answer, CHART, Choice, Choices, Notice, Shown, Source, TABLE, failed};
use crate::web::chart::Value;
use crate::web::fmt;
use crate::web::go_on::Go;
use crate::web::head::{Context, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::person::Person;
use crate::web::state;

const HOW: [&str; 6] = [
    "A receipt is an event of kind 9735, counted in the month that its publisher wrote in it (created_at). It counts once for \
     each invoice, with a valid amount and a zap request that matches it.",
    "This installation does not ask the server of the receiver whether it signed the receipt, and does not check the \
     signature of the request inside it. So the amounts are what the receipts state.",
    "Apart, in no sum and with no median: a receipt whose stated sender is the receiver (to self), one that the receiver \
     signed (by the receiver), and one above 1,000,000 sats (implausible).",
    "Not counted: a receipt with no valid amount or with a request that does not match it (invalid), and one whose invoice was \
     counted before (repeated).",
    "The median is the amount in the middle of those that count.",
    "A receipt names a receiver, and often an event and a sender, so the lists of the three count it more than once.",
];
/// The rows of a list of targets.
const TARGETS: u16 = 50;
/// The columns after the name of the row. A median stands beside the sum of what counts, and beside no other one.
const NUMBERS: [Head; 11] = [
    Head::Number("Receipts that count"),
    Head::Number("Sats"),
    Head::Number("Median, sats"),
    Head::Number("To self"),
    Head::Number("Sats to self"),
    Head::Number("By the receiver"),
    Head::Number("Sats by the receiver"),
    Head::Number("Implausible"),
    Head::Number("Invalid"),
    Head::Number("Repeated"),
    Head::Number("Without tags"),
];

pub(super) struct Amounts {
    own: Own,
    ask: ZapsAsk,
}

pub(super) struct Read {
    /// The months, with every receipt or with those of the target.
    over_time: ZapsDoc,
    /// The same where the page of `over_time` ends before its last month.
    whole: Option<ZapsDoc>,
    /// The month of the answer.
    month: Option<String>,
    /// The targets of that month, where the request asks for a type of them and for no one alone.
    list: Option<Result<ZapsDoc, ReadError>>,
}

impl Read {
    /// The items of the month of the answer, one for each type of target.
    fn of_month(&self) -> impl Iterator<Item = &Zaps> {
        let month = self.month.as_deref();
        let doc = self.whole.as_ref().unwrap_or(&self.over_time);
        items(doc).filter(move |item| Some(&*item.month) == month)
    }
}

fn items(doc: &ZapsDoc) -> impl DoubleEndedIterator<Item = &Zaps> {
    doc.items.iter().flat_map(|items| items.iter())
}

impl Asks for Amounts {
    const NAME: &'static str = "zaps";
    const PATH: &'static str = "/stats/zaps";
    const NUMBERS: &'static str = "The amounts of the receipts";
    const GO_ON: [Go; 3] = [
        Go::Question("cited"),
        Go::Question("authors"),
        Go::Question("events"),
    ];
    type Read = Read;

    fn of(own: Own, p: &mut Params) -> Amounts {
        let ask = ZapsAsk {
            range: range(p),
            target_type: p.one("target_type", params::word),
            target: p.one("target", Zapped::parse),
            as_of: p.one("as_of", insert_day),
        };
        Amounts { own, ask }
    }

    async fn read(&self, visit: &Visit) -> Result<Read, ReadError> {
        let (q, budget) = (visit.query(), visit.budget());
        let listed = self.listed();
        // the list has the rows and the cursor of the request, and the chart its months
        let (target_type, page) = match listed {
            Some(_) => (None, all()),
            None => (self.ask.target_type, self.own.paging(all().limit)),
        };
        let ask = ZapsAsk {
            target_type,
            ..self.ask.clone()
        };
        let over_time = stats::zaps(q, &ask, page, budget).await?;
        let whole = whole_of(&over_time, stats::zaps(q, &ask, all(), budget)).await?;
        let as_of = &over_time.citation.cut.as_of;
        let counted = |doc: &ZapsDoc| {
            let items = items(doc).filter(|item| item.receipts.is_some());
            items.map(|item| item.month.clone()).collect()
        };
        let docs = (&over_time, whole.as_ref());
        let month = self.own.month_of_answer(as_of, docs, counted);
        let list = match (&month, listed) {
            (Some((_, range)), Some(target_type)) => {
                let ask = ZapsAsk {
                    range: *range,
                    target_type: Some(target_type),
                    ..self.ask.clone()
                };
                let page = self.own.paging(TARGETS);
                Some(stats::zaps(q, &ask, page, budget).await)
            }
            _ => None,
        };
        Ok(Read {
            month: month.map(|(month, _)| month),
            over_time,
            whole,
            list,
        })
    }

    fn question(&self) -> Question {
        let own = &self.own;
        let mut fields = own.time_fields(true);
        fields.push(own.field("target", "Only one key or event", "npub1…, note1…"));
        Question {
            choices: Choices {
                groups: vec![
                    ("Period", own.spans(Period::Month)),
                    ("Listed", self.lists()),
                ],
            },
            fields,
            notices: vec![claim(None)],
            ..Question::default()
        }
    }

    fn shown<'a>(&'a self, context: &Context, read: &'a Read) -> (Question, Counted<'a>) {
        let doc = &read.over_time;
        let counted = Counted {
            complete: &doc.complete,
            citation: &doc.citation,
            missing: &doc.missing,
        };
        let periods = periods(doc);
        let span = self.own.span(&doc.range, Period::Month);
        let mut question = Question {
            answer: self.answer(&periods, read),
            nothing: Some(self.nothing(doc, &periods, span)),
            silent: state::word("items", &doc.missing),
            notices: vec![claim(doc.top10_signer_share)],
            how: HOW.map(fmt::said).into(),
            sources: self.sources(context, read, counted.as_of_ms()),
            ..self.question()
        };
        if question.silent.is_some() {
            return (question, counted);
        }
        let starts = items(doc).map(|item| &*item.month);
        let (last, next) = self.own.cut(doc.page.next.as_deref(), starts);
        question.draw(self.over_time(doc, last), &counted, next);
        question.under.extend(unknown(read.of_month()));
        question.under.extend(self.page_of_target(context, read));
        question.parts.extend(self.list(read));
        question
            .parts
            .extend(self.months(&periods, doc, last, json_of(&question.sources)));
        (question, counted)
    }
}

/// What a receipt is worth as a proof, and who signed most of them.
fn claim(top10: Option<f64>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{{ share }} of all the receipts that count in the period were signed by the <span class="d">10</span> servers that signed the most."#,
        ext = "html"
    )]
    struct Signers {
        share: Html,
    }
    let said = "A receipt is a claim of its publisher: it proves no payment.";
    let signers = top10.map(|share| {
        Html::of(&Signers {
            share: fmt::share(share),
        })
    });
    Notice {
        lead: "Receipt amounts (unverified)".to_owned(),
        lines: [Html::text(said)].into_iter().chain(signers).collect(),
        ..Notice::default()
    }
    .into()
}

fn periods(doc: &ZapsDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: None,
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &[],
        left_out: &[],
        none: "no receipt seen",
    }
}

/// The receipts of a month that say nothing.
fn unknown<'a>(mut of_month: impl Iterator<Item = &'a Zaps>) -> Option<Html> {
    let item = of_month.find(|item| item.unknown > 0)?;
    let (n, month) = (item.unknown, month_said(&item.month));
    Some(fmt::said(&format!(
        "{} of {month} {} stored without {} tags: whom {} and what is stated is not known.",
        fmt::counted(n, "receipt"),
        if n == 1 { "is" } else { "are" },
        if n == 1 { "its" } else { "their" },
        if n == 1 { "it names" } else { "they name" },
    )))
}

fn first_day(month: &str) -> String {
    format!("{month}-01")
}

/// The words of a type of target: a row of its list, and a chart of one target.
fn words(of: ZapTarget) -> (&'static str, &'static str, &'static str) {
    match of {
        ZapTarget::Receiver => ("receivers", "Receiver", "named as the receiver"),
        ZapTarget::Event => ("zapped events", "Zapped event", "named as the zapped event"),
        ZapTarget::Sender => ("senders", "Stated sender", "named as the sender"),
    }
}

/// The cells of `item` after its name. The column of a number has its form: 800 cells with a form of their own take 20 KB.
fn cells(item: &Zaps) -> impl Iterator<Item = Cell> {
    let n = |n: Option<u64>| match n {
        Some(n) => Html::text(&fmt::count(n)),
        None => state::unknown(MissingWord::NotMeasured.label()),
    };
    let amount = |msat: Option<u64>| match msat {
        Some(msat) => Html::text(&sats(msat)),
        None => Html::text("–"),
    };
    let count = |of: Option<ZapClass>| of.map(|of| of.count);
    let stated = |of: Option<ZapClass>| of.map(|of| of.msat);
    let is_known = item.receipts.is_some();
    // one word for the whole row of a month that has no number
    let rest = move |cell: Html| if is_known { cell } else { Html::default() };
    let cells = [
        n(item.receipts),
        rest(amount(item.msat)),
        rest(amount(item.p50_msat)),
        rest(n(count(item.own))),
        rest(amount(stated(item.own))),
        rest(n(count(item.receiver_signed))),
        rest(amount(stated(item.receiver_signed))),
        rest(n(item.implausible)),
        rest(n(item.invalid)),
        rest(n(item.repeated)),
        n(Some(item.unknown)),
    ];
    cells.into_iter().map(Cell::from)
}

fn heads(first: &'static str) -> Vec<Head> {
    [Head::Words(first)].into_iter().chain(NUMBERS).collect()
}

impl Amounts {
    /// The type of the targets that the page lists.
    fn listed(&self) -> Option<ZapTarget> {
        self.ask.target_type.filter(|_| self.ask.target.is_none())
    }

    /// The hex of the target.
    fn target(&self) -> Option<String> {
        self.ask.target.map(|of| {
            hex::encode(match of {
                Zapped::Key(key) => key.0,
                Zapped::Event(id) | Zapped::Hex(id) => id.0,
            })
        })
    }

    /// What stands under the months: nothing, or the targets of one type.
    fn lists(&self) -> Vec<Choice> {
        let here = self.ask.target_type;
        let is_whole = self.ask.target.is_none();
        let to = |word| {
            let without = ["target", "cursor"];
            self.own.to(&without, &[("target_type", word)])
        };
        let of = |text: &str, target_type: Option<ZapTarget>| Choice {
            text: text.to_owned(),
            href: to(target_type.map_or("", ZapTarget::word)),
            is_here: is_whole && here == target_type,
        };
        let types = [ZapTarget::Receiver, ZapTarget::Event, ZapTarget::Sender];
        let one = self.ask.target.map(|target| Choice {
            text: match target {
                Zapped::Key(_) => "this key",
                Zapped::Event(_) => "this event",
                Zapped::Hex(_) => "this id",
            }
            .to_owned(),
            href: self.own.to(&["cursor"], &[]),
            is_here: true,
        });
        let every = [of("every receipt", None)];
        let types = types.map(|target_type| of(words(target_type).0, Some(target_type)));
        every.into_iter().chain(types).chain(one).collect()
    }

    /// In the place of the amount where no month has one.
    fn nothing(&self, doc: &ZapsDoc, periods: &Periods<'_>, span: (i64, i64)) -> (String, String) {
        let is_known = items(doc).all(|item| item.unknown == 0);
        let names = match (self.ask.target, is_known) {
            (None, true) => "",
            (None, false) => " is known",
            (Some(Zapped::Key(_)), true) => " names this key",
            (Some(Zapped::Event(_)), true) => " names this event",
            (Some(Zapped::Hex(_)), true) => " names this id",
            (Some(Zapped::Key(_)), false) => " is known to name this key",
            (Some(Zapped::Event(_)), false) => " is known to name this event",
            (Some(Zapped::Hex(_)), false) => " is known to name this id",
        };
        let lead = format!("No zap receipt that counts{names}");
        if is_known {
            return periods.nothing(lead, &self.own, None, span);
        }
        let why = "Receipts of this time are stored without their tags: whom they name and what they state is not known.";
        (lead, why.to_owned())
    }

    /// The amount of the month of the answer. A key can be the receiver and the sender: the first of them that has a number.
    fn answer(&self, periods: &Periods<'_>, read: &Read) -> Option<Answered> {
        let item = read.of_month().find(|item| item.receipts.is_some())?;
        let (receipts, msat) = item.receipts.zip(item.msat)?;
        let of = match item.target_type {
            Some(of) if self.ask.target.is_some() => format!(", {}", words(of).2),
            _ => String::new(),
        };
        let median = item.p50_msat.map(|median| {
            (
                fmt::said(&sats(median)),
                "sats, the median of them".to_owned(),
            )
        });
        let count = (
            fmt::number(receipts),
            format!(
                "{} that count{}{of}",
                fmt::things(receipts, "receipt"),
                if receipts == 1 { "s" } else { "" }
            ),
        );
        let answer = Answer {
            // less than a sat is no 0
            value: match msat {
                1..1_000 => fmt::said(&sats(msat)).into(),
                _ => Shown::Count(msat / 1_000),
            },
            words: fmt::said(&format!(
                "sats stated in {}{}",
                month_said(&item.month),
                periods.state_of_month(&item.month).words()
            )),
            change: None,
            also: [count].into_iter().chain(median).collect(),
        };
        Some(answer.into())
    }

    /// The sats of each month: a chart, or one for each type that the target has.
    fn over_time<'a>(&self, doc: &'a ZapsDoc, last: Option<&str>) -> OverTime<'a> {
        let periods = periods(doc);
        let own = || items(doc).filter(|item| Some(&*item.month) != last);
        let types: BTreeSet<ZapTarget> = own()
            .filter(|item| item.receipts.is_some())
            .filter_map(|item| item.target_type)
            .collect();
        let line = |target_type: Option<ZapTarget>| {
            let of =
                own().filter(|item| item.receipts.is_none() || item.target_type == target_type);
            let points = of.filter_map(|item| {
                let start = Date::parse_day(&first_day(&item.month))?.days();
                let (value, cells) = match (item.receipts, item.msat) {
                    (Some(receipts), Some(msat)) => {
                        let sats_of = fmt::float(msat) / 1_000.0;
                        let median = item.p50_msat.map(sats).unwrap_or_default();
                        let value = periods.state_of_month(&item.month).drawn(sats_of);
                        (value, vec![fmt::count(receipts), median])
                    }
                    _ => (Value::None(MissingWord::NotMeasured.label()), Vec::new()),
                };
                Some((start, (value, cells)))
            });
            let mut points: BTreeMap<i64, (Value, Vec<String>)> = points.collect();
            // a receipt of the month that is not known can be of this type too
            let unknown = own().filter(|item| item.unknown > 0);
            let unknown = unknown.filter_map(|item| Date::parse_day(&first_day(&item.month)));
            for start in unknown {
                let not_known = Value::None(MissingWord::NotMeasured.label());
                points
                    .entry(start.days())
                    .or_insert((not_known, Vec::new()));
            }
            let points = points.into_iter();
            let (values, beside) = points
                .map(|(start, (value, cells))| ((start, value), (start, cells)))
                .unzip();
            Line {
                name: target_type.map_or("", |of| words(of).2).to_owned(),
                kind: None,
                values,
                beside,
                then: Vec::new(),
            }
        };
        let lines = if types.is_empty() {
            vec![line(None)]
        } else {
            types.into_iter().map(|of| line(Some(of))).collect()
        };
        OverTime {
            periods,
            what: "Sats that the receipts state",
            unit: "sats",
            span: self.own.span(&doc.range, Period::Month),
            most_days: MOST_DAYS,
            lines,
            is_one_whole: false,
            against: None,
            heads: vec!["receipts that count".to_owned(), "median, sats".to_owned()],
        }
    }

    /// The numbers of each month, the newest first: what counts, and each class that does not.
    fn months(
        &self,
        periods: &Periods<'_>,
        doc: &ZapsDoc,
        last: Option<&str>,
        json: Option<&str>,
    ) -> Option<Block> {
        let has_types = self.ask.target.is_some();
        let own: Vec<&Zaps> = items(doc)
            .filter(|item| Some(&*item.month) != last)
            .collect();
        if own.is_empty() {
            return None;
        }
        let row = |item: &&Zaps| {
            let state = match periods.state_of_month(&item.month) {
                state if state.is_running() => state.words(),
                _ => "",
            };
            let of = item.target_type.filter(|_| has_types);
            let of = of.map_or(String::new(), |of| format!(", {}", words(of).2));
            let name = format!("{}{state}{of}", item.month);
            let name = Cell::from(fmt::said(&name));
            [name].into_iter().chain(cells(item)).collect()
        };
        let shown = own.iter().rev().take(NEWEST).map(row).collect();
        let table = Html::from(Table {
            what: "The receipts of each month",
            heads: &heads("Month"),
            rows: shown,
        });
        let more = own.len().saturating_sub(NEWEST);
        let table = newest(table, more, &["row", "rows"], json);
        Some(Block {
            id: "months",
            head: "Each month: what counts, and what stands apart".to_owned(),
            body: Body::Html(table),
            is_wide: true,
        })
    }

    /// The targets of the month of the answer, the largest amount first.
    fn list(&self, read: &Read) -> Option<Block> {
        let target_type = self.listed()?;
        let (many, one, _) = words(target_type);
        let month = month_said(read.month.as_deref()?);
        let head = format!("The {many} of {month}, the largest amount first");
        let doc = match read.list.as_ref()? {
            Ok(doc) => doc,
            Err(e) => {
                return Some(Block {
                    id: "targets",
                    body: Body::Html(failed(None, e)),
                    head,
                    is_wide: true,
                });
            }
        };
        let row = |item: &Zaps| {
            let target = item.target.as_deref().unwrap_or_default();
            // each is the same page for itself
            let to = |target: &str| {
                let with = [("target_type", target_type.word()), ("target", target)];
                Some(self.own.to(&["cursor", "limit"], &with))
            };
            let person = match target_type {
                ZapTarget::Event => None,
                ZapTarget::Receiver | ZapTarget::Sender => Person::of(target, None),
            };
            let name = match person {
                Some(person) => Cell::name(&person.short(), to(&person.npub)),
                None => Cell::name(&fmt::cut_id(target), to(target)),
            };
            [name].into_iter().chain(cells(item)).collect()
        };
        // a month with no target that is known has one item with no name
        let named = items(doc).filter(|item| item.target.is_some());
        let rows: Vec<Vec<Cell>> = named.map(row).collect();
        let body = if rows.is_empty() {
            Html::text(&format!(
                "No receipt of {month} that is stored with its tags names one."
            ))
        } else {
            let table = Html::from(Table {
                what: &head,
                heads: &heads(one),
                rows,
            });
            let next = doc.page.next.as_deref();
            let next = next.map(|next| {
                Html::of(&More {
                    href: self.own.to(&[], &[("cursor", next)]),
                    many,
                })
            });
            Html::of(&Lines {
                lines: [table].into_iter().chain(next).collect(),
            })
        };
        Some(Block {
            id: "targets",
            head,
            body: Body::Html(body),
            is_wide: true,
        })
    }

    /// The page of the one key.
    fn page_of_target(&self, context: &Context, read: &Read) -> Option<Html> {
        #[derive(Template)]
        #[template(
            source = r#"The receipts that name one key: <a href="{{ href }}">its author page</a>."#,
            ext = "html"
        )]
        struct Author {
            href: String,
        }
        // an id with no type is a key where a receipt names it as one
        let mut types = items(&read.over_time).filter_map(|item| item.target_type);
        let is_key = matches!(self.ask.target, Some(Zapped::Key(_)))
            || types.any(|of| of != ZapTarget::Event);
        if !is_key {
            return None;
        }
        let person = Person::of(&self.target()?, None)?;
        context.leads(crate::web::author::PATH).then(|| {
            Html::of(&Author {
                href: person.path(),
            })
        })
    }

    fn sources(&self, context: &Context, read: &Read, as_of_ms: i64) -> Vec<Source> {
        let views = ["bb.zap_month", "bb.zap_signer_month"];
        let source = |of, read: Option<&ZapsDoc>, json: String, sql: Option<String>| {
            let source = Source {
                sql: sql.filter(|_| self.ask.as_of.is_none()),
                ..Source::new(&views, as_of_ms).of_list(context.json(json))
            };
            source.of_part(of, read.map(|doc| &doc.citation))
        };
        let (from, to) = self.own.span(&read.over_time.range, Period::Month);
        let months = format!(
            "month >= '{}' AND month <= '{}'",
            fmt::day(from),
            fmt::day(to)
        );
        let listed = self.listed();
        let limit = match listed {
            Some(_) => all().limit,
            None => self.own.limit(all().limit),
        };
        let limit = limit.to_string();
        let without: &[&str] = match listed {
            Some(_) => &["target_type", "cursor"],
            None => &[],
        };
        let document = self.own.document(without, &[("limit", &*limit)]);
        let sql = match self.target() {
            None => format!(
                "SELECT month, sum(receipts) AS receipts, sum(msat) AS msat\nFROM bb.zap_month\nWHERE target_type = 'p' AND {months}\nGROUP BY month\nORDER BY month"
            ),
            Some(target) => {
                let of = self.ask.target_type.map_or(String::new(), |of| {
                    format!(" AND target_type = '{}'", of.word())
                });
                format!(
                    "SELECT month, target_type, receipts, msat, p50_msat\nFROM bb.zap_month\nWHERE target = '{target}'{of} AND {months}\nORDER BY month, target_type"
                )
            }
        };
        let over_time = Some(&read.over_time);
        let mut sources = vec![source(CHART, over_time, document, Some(sql))];
        if let (Some(target_type), Some(month), Some(list)) = (listed, &read.month, &read.list) {
            let limit = self.own.limit(TARGETS).to_string();
            let with = [("month", &**month), ("limit", &*limit)];
            let document = self.own.document(&["since", "until"], &with);
            let sql = format!(
                "SELECT target, receipts, msat, p50_msat\nFROM bb.zap_month\nWHERE target_type = '{}' AND month = '{month}-01'\nORDER BY msat DESC, target\nLIMIT {limit}",
                target_type.word()
            );
            // the statement has the first page of the list
            let is_first = !self.own.address.has("cursor");
            let sql = is_first.then_some(sql);
            sources.push(source(TABLE, list.as_ref().ok(), document, sql));
        }
        sources
    }
}

/// The way to the rest of a list.
#[derive(Template)]
#[template(
    source = r#"<p class="more"><a href="{{ href }}">The next {{ many }}</a></p>"#,
    ext = "html"
)]
struct More<'a> {
    href: String,
    many: &'a str,
}
