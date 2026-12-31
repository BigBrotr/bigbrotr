//! `/stats/<question>` for the questions of `core::questions`: one page for all of them, made from the answer that the API gives
//! to the same request. It asks twice: what the reader asks, for the list of the rows, and the same of the one kind of its
//! first row, for the picture and the months.

use std::collections::{BTreeMap, BTreeSet};

use askama::Template;
use axum::extract::RawQuery;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{Answer, ProblemField};
use bigbrotr_core::questions::{self, Asked, Cell, Line, QUESTIONS, Question, Table, Takes, Word};
use bigbrotr_core::time::Date;
use bigbrotr_query::ReadError;
use bigbrotr_query::question::{ask, read, sql, table};

use super::address::Address;
use super::blocks::{self, Choice, Choices, Field, Info, Notice, Pager, Source, Title, refused};
use super::chart::{self, Chart, Frame, Tables};
use super::fmt::{self, DAY_MS};
use super::go_on::Go;
use super::head::{Context, Share, Visit};
use super::home::month_said;
use super::html::Html;
use super::page::{Cited, Page, Place};
use super::relay_cells::{joined, latency, with};
use crate::http::{Pages, Problem, params};

/// The rows of the list where the reader asks for no other number.
const ROWS: u16 = 25;
/// The most rows of the list that a page has room for.
const MOST_ROWS: u16 = 75;
/// The most months that a page has room for.
const MOST_MONTHS: usize = 24;
/// The most rows that a page of the API has: more of one kind than those months have.
const OF_KIND: u16 = 500;
/// The parameters of the list, which the form has not.
const OF_THE_LIST: [&str; 4] = ["sort", "limit", "cursor", "format"];

pub(super) fn pages(pages: Pages) -> Pages {
    QUESTIONS.iter().fold(pages, |pages, &question| {
        let handler = move |visit: Visit, tables: Tables, RawQuery(query): RawQuery| async move {
            answer(question, visit, tables, &query.unwrap_or_default()).await
        };
        pages.public(&path(question), get(handler))
    })
}

fn path(question: &Question) -> String {
    format!("{}/{}", Place::Statistics.path(), question.name)
}

/// An answer, and its rows as they are shown.
struct Read {
    asked: Asked,
    answer: Answer,
    table: Table,
}

async fn answer(
    question: &'static Question,
    visit: Visit,
    tables: Tables,
    query: &str,
) -> Result<Response, Problem> {
    let given = params::pairs(query)?;
    let address = Address::of(&given);
    let path = path(question);
    if address.0 != given {
        // A form sends its empty fields too.
        return Ok(Redirect::to(&address.to(&path, &[], &[])).into_response());
    }
    let shown = Shown {
        question,
        path,
        address,
        context: visit.context(),
        tables,
    };
    match shown.read(&visit).await {
        Ok((list, of_kind)) => {
            let page = shown.page(visit.page(question.asks), &list, of_kind.as_ref());
            Ok(page.into_response())
        }
        Err(ReadError::InvalidFilter { errors }) => {
            let page = shown.refused(visit.page(question.asks), &errors);
            Ok(super::answer(StatusCode::BAD_REQUEST, page))
        }
        Err(e) => Err(e.into()),
    }
}

/// A block of the page under the picture.
struct Block {
    id: &'static str,
    head: String,
    body: Html,
}

#[derive(Template)]
#[template(path = "answer.html")]
struct AnswerPage<'a> {
    page: Page,
    /// The list of the questions, where this serve has it.
    index: Option<String>,
    title: Html,
    notices: Vec<Html>,
    said: Html,
    choices: Html,
    path: &'a str,
    fields: Vec<Html>,
    /// The parameters that no field has.
    others: Vec<&'a (String, String)>,
    /// The request has a value that no choice has.
    is_open: bool,
    picture: Html,
    /// What stands beside the numbers.
    notes: Vec<Html>,
    blocks: Vec<Block>,
}

/// A request for the page of a question.
struct Shown<'a> {
    question: &'static Question,
    path: String,
    address: Address,
    context: &'a Context,
    tables: Tables,
}

impl Shown<'_> {
    /// The list, and the months of the kind of its first row; without a row, and on a later page of the list, the list alone.
    async fn read(&self, visit: &Visit) -> Result<(Read, Option<Read>), ReadError> {
        let given = self.address.0.iter().filter(|(name, _)| name != "tables");
        let mut asked = read(self.question, &given.cloned().collect::<Vec<_>>())?;
        if asked.is_file {
            let why = format!("a page is no file: it is at {}", self.question.path());
            let errors = vec![ProblemField::new("format", why)];
            return Err(ReadError::InvalidFilter { errors });
        }
        asked.limit = if self.address.has("limit") {
            asked.limit.min(MOST_ROWS)
        } else {
            ROWS
        };
        let list = self.ask(visit, asked).await?;
        let first = list
            .table
            .rows
            .first()
            .filter(|_| list.asked.after.is_none());
        let Some(first) = first else {
            return Ok((list, None));
        };
        let asked = Asked {
            kinds: kind_of(first).map_or(list.asked.kinds.clone(), |kind| vec![kind]),
            order: self.question.orders[0],
            limit: OF_KIND,
            ..list.asked.clone()
        };
        let of_kind = self.ask(visit, asked).await?;
        Ok((list, Some(of_kind)))
    }

    async fn ask(&self, visit: &Visit, asked: Asked) -> Result<Read, ReadError> {
        let answer = ask(visit.query(), self.question, &asked, visit.budget()).await?;
        let table = table(self.question, &answer)?;
        Ok(Read {
            asked,
            answer,
            table,
        })
    }

    /// The page with nothing answered.
    fn blank(&self, page: Page) -> AnswerPage<'_> {
        let asks = self.question.asks;
        let meaning = self.question.how.first().copied().unwrap_or_default();
        let info = Info {
            id: "question",
            of: asks.to_owned(),
            text: meaning.to_owned(),
        };
        let title = Title {
            kind: asks.to_owned(),
            info: Some(info.into()),
            ..Title::default()
        };
        let then = self.question.then.iter().map(|name| Go::Question(name));
        let page = Page {
            title: asks.to_owned(),
            place: Some(Place::Statistics),
            tables: self.tables,
            method: self
                .question
                .how
                .iter()
                .map(|line| fmt::said(line))
                .collect(),
            share: Some(Share {
                path: self.path.clone(),
                description: meaning.to_owned(),
            }),
            ..page.going_on(&then.collect::<Vec<_>>())
        };
        let own = self.question.parameters();
        let own = own.filter(|of| !OF_THE_LIST.contains(&of.name));
        let fields = own.clone().map(|of| {
            let field = Field {
                id: format!("f-{}", of.name),
                name: of.name.to_owned(),
                label: of.flag,
                value: self.given(of.name).to_owned(),
                hint: of.value,
                is_wide: false,
                note: Some(Html::text(of.says)),
            };
            field.into()
        });
        let is_field = |name: &str| own.clone().any(|of| of.name == name);
        let others = self.address.0.iter();
        AnswerPage {
            page,
            index: self.context.to(Place::Statistics.path(), ""),
            title: title.into(),
            notices: Vec::new(),
            said: Html::default(),
            choices: Html::default(),
            path: &self.path,
            fields: fields.collect(),
            others: others
                .filter(|(name, _)| !is_field(name) && name != "cursor")
                .collect(),
            is_open: true,
            picture: Html::default(),
            notes: Vec::new(),
            blocks: Vec::new(),
        }
    }

    fn refused(&self, page: Page, errors: &[ProblemField]) -> Html {
        Html::of(&AnswerPage {
            notices: vec![refused(&self.path, &self.address, errors)],
            ..self.blank(page)
        })
    }

    fn page(&self, page: Page, list: &Read, of_kind: Option<&Read>) -> Html {
        let answer = &list.answer;
        let (choices, is_chosen) = self.choices(list);
        let said = of_kind.and_then(|_| self.said(list));
        let picture = of_kind
            .and_then(|of_kind| self.picture(list, of_kind))
            .unwrap_or_default();
        let as_of = answer.as_of.as_deref();
        let days = as_of.and_then(Date::parse_day).map(Date::days);
        let as_of_ms = days.map_or(0, |day| (day + 1) * DAY_MS);
        let cited = answer.cite.clone().map(|line| Cited {
            answer: said.as_ref().and_then(blocks::Answer::in_full),
            line,
            link: as_of.map(|day| self.to(&["tables"], &[("as_of", day)])),
            recipe: None,
        });
        let notes = answer.notes();
        let notes: Vec<Html> = notes
            .iter()
            .map(|note| fmt::said(&fmt::sentence(note)))
            .collect();
        let (notices, notes) = match answer.why_none {
            Some(_) => {
                let notice = Notice {
                    lead: "No number here".to_owned(),
                    lines: notes,
                    ..Notice::default()
                };
                (vec![notice.into()], Vec::new())
            }
            None => (Vec::new(), notes),
        };
        let blank = self.blank(page);
        let page = Page {
            as_of_ms: Some(as_of_ms),
            numbers: vec![picture.numbers],
            sources: self.sources(list, of_kind, as_of_ms),
            cli: cited.as_ref().and_then(Cited::command),
            cited,
            ..blank.page
        };
        let months = of_kind.and_then(|of_kind| self.months(of_kind));
        Html::of(&AnswerPage {
            page,
            notices,
            said: said.map(Html::from).unwrap_or_default(),
            choices: choices.into(),
            is_open: !is_chosen || self.address.has("as_of"),
            picture: picture.figure,
            notes,
            blocks: months.into_iter().chain(self.rows(list)).collect(),
            ..blank
        })
    }

    fn said(&self, list: &Read) -> Option<blocks::Answer> {
        let mut words = list.table.said.iter().map(|word| match word {
            Word::Text(text) => Html::text(text),
            Word::Cell(Cell::Month(month)) => month_of(&list.answer, month),
            Word::Cell(of @ Cell::Relays(..)) => Html::text(&format!("{} relays", text(of))),
            Word::Cell(Cell::Kind(kind)) => self.kind(*kind),
            Word::Cell(of) => value(of),
        });
        Some(blocks::Answer {
            value: words.next()?.into(),
            words: joined(&words.collect::<Vec<_>>()),
            ..blocks::Answer::default()
        })
    }

    /// The first row of the list, and beside it all that came in its month and is of its kind.
    fn picture(&self, list: &Read, of_kind: &Read) -> Option<Chart> {
        let (month, _, _) = list.table.by_month.first()?;
        let lines = of_kind.table.by_month.iter().zip(&of_kind.table.lines);
        let lines = lines.filter(|((of, _, _), _)| of == month);
        let mut lines: Vec<&Line> = lines.map(|(_, line)| line).collect();
        lines.sort_by(|a, b| a.of.cmp(&b.of));
        let rows = lines.into_iter().map(|line| chart::Spread {
            name: format!("{} relays", text(&line.of)),
            events: line.events,
            within: line.within_ms.map(|ms| (ms.into(), under(ms))),
        });
        let [of, axis] = of_kind.table.picture;
        let kinds = of_kind.asked.kinds.iter().map(|kind| kind_said(*kind));
        let of = kinds.chain([format!("{}: {of}", month_said(month))]);
        let of = capital(&of.collect::<Vec<_>>().join(", "));
        let frame = Frame {
            id: "within",
            what: &of,
            is_narrow: false,
        };
        Some(chart::spread(
            &frame,
            [&of, axis],
            &rows.collect::<Vec<_>>(),
        ))
    }

    /// Every month from the last one with a number back to the first one, as far as there is room.
    fn months(&self, read: &Read) -> Option<Block> {
        let mut months: BTreeMap<&str, BTreeMap<&Cell, &Cell>> = BTreeMap::new();
        for (month, of, number) in &read.table.by_month {
            months.entry(month).or_default().insert(of, number);
        }
        let columns: BTreeSet<&Cell> = months.values().flat_map(BTreeMap::keys).copied().collect();
        let first = Date::parse_month(months.keys().next()?)?;
        let last = Date::parse_month(months.keys().next_back()?)?;
        let all = std::iter::successors(Some(first), |month| Some(month.next_month()));
        let mut all: Vec<String> = all
            .take_while(|month| *month <= last)
            .map(questions::month_of)
            .collect();
        all.reverse();
        let has_more = all.len() > MOST_MONTHS || read.answer.next.is_some();
        all.truncate(MOST_MONTHS);
        let kinds: Vec<String> = read.asked.kinds.iter().map(u16::to_string).collect();
        let kinds = kinds.join(",");
        let rows = all.iter().map(|month| {
            let with = [("month", month.as_str()), ("kinds", &*kinds)];
            let href = self.to(&["since", "until", "cursor"], &with);
            let name = link(href, month_of(&read.answer, month));
            let numbers = columns.iter().map(|column| {
                let number = months.get(month.as_str()).and_then(|of| of.get(column));
                let is_unknown = read.answer.months_not_recorded.contains(month);
                match number {
                    Some(number) => value(number),
                    None if is_unknown => Html::text("not recorded"),
                    None => Html::text("none"),
                }
            });
            let numbers = numbers.map(|number| (true, number));
            [(false, name)].into_iter().chain(numbers).collect()
        });
        let grid = Grid {
            what: read.table.of_months,
            heads: std::iter::once((false, "Month".to_owned()))
                .chain(columns.iter().map(|column| (true, text(column))))
                .collect(),
            rows: rows.collect(),
        };
        let of = read
            .asked
            .kinds
            .iter()
            .map(|kind| format!("{}, ", kind_said(*kind)));
        let head = format!("{}month by month", of.collect::<String>());
        let rest = has_more.then_some(()).and_then(|()| {
            let csv = self.file(&[("kinds", &*kinds)])?;
            Some(with(
                "The months before are in {}.",
                link(csv, Html::text("the file")),
            ))
        });
        let body = [Html::text(read.table.of_months), Html::of(&grid)];
        Some(Block {
            id: "months",
            head: capital(&head),
            body: joined(&body.into_iter().chain(rest).collect::<Vec<_>>()),
        })
    }

    /// The list, in the order of the reader.
    fn rows(&self, list: &Read) -> Option<Block> {
        let first = list.table.rows.first()?;
        let is_number: Vec<bool> = first
            .iter()
            .map(|cell| matches!(cell, Cell::Events(_) | Cell::Under(_)))
            .collect();
        let row = |row: &Vec<Cell>| {
            let cells = row
                .iter()
                .map(|cell| self.cell(&list.answer, kind_of(row), cell));
            is_number.iter().copied().zip(cells).collect()
        };
        let heads = list.table.heads.iter().map(|head| (*head).to_owned());
        let grid = Grid {
            what: "Every row",
            heads: is_number.iter().copied().zip(heads).collect(),
            rows: list.table.rows.iter().map(row).collect(),
        };
        let orders = self.question.orders.iter().map(|order| Choice {
            text: order.word.to_owned(),
            href: self.to(&["cursor"], &[("sort", order.word)]),
            is_here: order.word == list.asked.order.word,
        });
        let choices = Choices {
            groups: vec![("Order", orders.collect())],
        };
        let pager = Pager {
            rows: list.table.rows.len(),
            first: list.asked.after.map(|_| self.to(&["cursor"], &[])),
            next: list
                .answer
                .next
                .as_ref()
                .map(|next| self.to(&[], &[("cursor", next)])),
        };
        Some(Block {
            id: "rows",
            head: "Every row".to_owned(),
            body: joined(&[choices.into(), Html::of(&grid), pager.into()]),
        })
    }

    /// The months and the kinds that a reader changes to, and whether the request is one of them.
    fn choices(&self, list: &Read) -> (Choices, bool) {
        let mut groups = Vec::new();
        if self.question.takes.contains(&Takes::Months) {
            let has_end = self.address.has("until") || self.address.has("month");
            let since = [("12 months", ""), ("all", "all")].map(|(text, since)| Choice {
                text: text.to_owned(),
                href: self.to(&["until", "month", "cursor"], &[("since", since)]),
                is_here: !has_end && self.given("since") == since,
            });
            groups.push(("Months", since.into()));
        }
        let kind = list.table.rows.first().and_then(|row| kind_of(row));
        if let Some(kind) = kind.filter(|_| self.question.takes.contains(&Takes::Kinds)) {
            let number = kind.to_string();
            let every = ("every kind".to_owned(), "");
            let kinds = [every, (kind_said(kind), &*number)].map(|(text, kinds)| Choice {
                text,
                href: self.to(&["cursor"], &[("kinds", kinds)]),
                is_here: self.given("kinds") == kinds,
            });
            groups.push(("Kinds", kinds.into()));
        }
        let is_here = |(_, values): &(_, Vec<Choice>)| values.iter().any(|choice| choice.is_here);
        let is_chosen = groups.iter().all(is_here);
        (Choices { groups }, is_chosen)
    }

    fn sources(&self, list: &Read, of_kind: Option<&Read>, as_of_ms: i64) -> Vec<Source> {
        let view = format!("bb.{}", self.question.count.table);
        let source = || Source::new(&[&view], as_of_ms);
        let limit = list.asked.limit.to_string();
        let of_list = Source {
            of: blocks::TABLE,
            json: self.json(&["tables"], &[("limit", &*limit)]),
            csv: self.file(&[]),
            sql: sql(self.question, &list.asked, &list.answer),
            ..source()
        };
        let of_kind = of_kind.map(|read| {
            let kinds: Vec<String> = read.asked.kinds.iter().map(u16::to_string).collect();
            let (kinds, limit) = (kinds.join(","), read.asked.limit.to_string());
            let with = [("kinds", &*kinds), ("limit", &*limit)];
            Source {
                of: blocks::CHART,
                cite: read
                    .answer
                    .cite
                    .clone()
                    .filter(|_| read.answer.cite != list.answer.cite),
                json: self.json(&["tables", "sort", "cursor"], &with),
                ..source()
            }
        });
        [of_list].into_iter().chain(of_kind).collect()
    }

    /// This page with other parameters.
    fn to(&self, without: &[&str], with: &[(&str, &str)]) -> String {
        self.address.to(&self.path, without, with)
    }

    /// The document of the request, where this serve answers it.
    fn json(&self, without: &[&str], with: &[(&str, &str)]) -> Option<String> {
        let path = self.question.path();
        self.context.json(self.address.to(&path, without, with))
    }

    /// Every row of the request as a file.
    fn file(&self, with: &[(&str, &str)]) -> Option<String> {
        let with: Vec<_> = with.iter().copied().chain([("format", "csv")]).collect();
        self.json(&["tables", "limit", "cursor"], &with)
    }

    /// The value of the parameter `name`; empty without one.
    fn given(&self, name: &str) -> &str {
        let given = self.address.0.iter().find(|(of, _)| of == name);
        given.map_or("", |(_, value)| value)
    }

    /// A cell of the list: the month leads to the page whose picture is of this row, the kind to its own page.
    fn cell(&self, answer: &Answer, kind: Option<u16>, cell: &Cell) -> Html {
        match cell {
            Cell::Month(month) => {
                let kind = kind.map(|kind| kind.to_string());
                let kind = kind.iter().map(|kind| ("kinds", kind.as_str()));
                let with: Vec<_> = [("month", month.as_str())]
                    .into_iter()
                    .chain(kind)
                    .collect();
                link(
                    self.to(&["since", "until", "cursor"], &with),
                    month_of(answer, month),
                )
            }
            Cell::Kind(kind) => self.kind(*kind),
            _ => value(cell),
        }
    }

    /// The name of a kind, which leads to its page.
    fn kind(&self, kind: u16) -> Html {
        let words = Html::text(&kind_said(kind));
        match self.context.kind(kind) {
            Some(href) => link(href, words),
            None => words,
        }
    }
}

/// A table that scrolls to the side where it has no room. `true`: a column of numbers.
#[derive(Template)]
#[template(
    source = r#"<div class="scroll-x" tabindex="0" role="region" aria-label="{{ what }}"><table class="tbl dense"><thead><tr>{% for (is_number, head) in heads %}<th{% if *is_number %} class="num"{% endif %}>{{ head }}</th>{% endfor %}</tr></thead><tbody>{% for row in rows %}<tr>{% for (is_number, cell) in row %}<td class="{% if *is_number %}num{% else %}w{% endif %}">{{ cell }}</td>{% endfor %}</tr>{% endfor %}</tbody></table></div>"#,
    ext = "html"
)]
struct Grid<'a> {
    what: &'a str,
    heads: Vec<(bool, String)>,
    rows: Vec<Vec<(bool, Html)>>,
}

fn link(href: String, words: Html) -> Html {
    #[derive(Template)]
    #[template(source = r#"<a href="{{ href }}">{{ words }}</a>"#, ext = "html")]
    struct Link {
        href: String,
        words: Html,
    }
    Html::of(&Link { href, words })
}

fn kind_of(row: &[Cell]) -> Option<u16> {
    row.iter().find_map(|cell| match cell {
        Cell::Kind(kind) => Some(*kind),
        _ => None,
    })
}

/// `kind 1 text note`.
fn kind_said(kind: u16) -> String {
    format!("kind {kind} {}", Kind(kind).name())
        .trim_end()
        .to_owned()
}

/// `December 2026 so far`: more events of it can come into the numbers.
fn month_of(answer: &Answer, month: &str) -> Html {
    let so_far = if answer.runs(month) { " so far" } else { "" };
    fmt::said(&format!("{}{so_far}", month_said(month)))
}

/// A cell in words, as the head of a column.
fn text(cell: &Cell) -> String {
    match cell {
        Cell::Month(month) => month_said(month),
        Cell::Kind(kind) => kind_said(*kind),
        Cell::Relays(from, Some(to)) if from == to => from.to_string(),
        Cell::Relays(from, Some(to)) => format!("{from} to {to}"),
        Cell::Relays(from, None) => format!("{from} or more"),
        Cell::Events(events) => fmt::count(*events),
        Cell::Under(ms) => format!("under {ms} ms"),
    }
}

/// A cell as a value.
fn value(cell: &Cell) -> Html {
    match cell {
        Cell::Events(events) => fmt::number(*events),
        Cell::Under(ms) => under(*ms),
        cell => fmt::said(&text(cell)),
    }
}

fn under(ms: u32) -> Html {
    let time = match ms {
        0..2_000 => latency(ms.into()),
        ms => fmt::quantities(&fmt::delay(ms.into())),
    };
    with("under {}", time)
}

/// `text` with a capital first.
fn capital(text: &str) -> String {
    fmt::sentence(text).trim_end_matches('.').to_owned()
}
