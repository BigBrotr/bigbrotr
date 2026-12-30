//! A table of a question: what a month is made of, a row for each kind, relay or target.

use askama::Template;

use super::count::kind_said;
use super::over_time::{NEWEST, newest};
use crate::web::author;
use crate::web::blocks::First;
use crate::web::fmt;
use crate::web::head::Context;
use crate::web::html::Html;
use crate::web::once::Once;
use crate::web::person::Person;

/// The head of a column.
#[derive(Clone, Copy)]
pub(super) enum Head {
    Words(&'static str),
    Number(&'static str),
    /// A small chart of the row.
    Drawing(&'static str),
    /// A bar of the numbers of the row, which stand beside it or under a key over the table.
    Bar,
}

pub(super) struct Cell {
    of: Html,
    href: Option<String>,
}

impl From<Html> for Cell {
    fn from(of: Html) -> Cell {
        Cell { of, href: None }
    }
}

impl Cell {
    /// Its bytes in the HTML of a table.
    fn bytes(&self) -> usize {
        self.of.as_str().len() + self.href.as_ref().map_or(0, String::len)
    }

    /// A number, and the page of what it counts.
    pub(super) fn counted(of: Html, href: String) -> Cell {
        Cell {
            of,
            href: Some(href),
        }
    }

    /// The name of a kind, and its page.
    pub(super) fn kind(context: &Context, kind: u16) -> Cell {
        Cell::name(&kind_said(kind), context.kind(kind))
    }

    /// The holder of the hex key `pubkey` by the npub, and the page of the author.
    pub(super) fn author(context: &Context, pubkey: &str) -> Cell {
        match Person::of(pubkey, None) {
            Some(person) => {
                let href = context.leads(author::PATH).then(|| person.path());
                Cell::name(&person.short(), href)
            }
            None => Cell::name(pubkey, None),
        }
    }

    /// A name of a stranger, cut when it is long (`fmt::stated`), or of this program, and its page.
    pub(super) fn name(name: &str, href: Option<String>) -> Cell {
        Cell {
            of: Html::text(&fmt::stated(name)),
            href,
        }
    }
}

#[derive(Template)]
#[template(
    source = r#"{% if let Some(line) = once.line() %}{{ line }}{% endif %}{% if is_list %}<table class="tbl rows wide dense" aria-label="{{ table.what }}">{% else %}<div class="scroll-x" tabindex="0" role="region" aria-label="{{ table.what }}"><table class="tbl dense">{% endif %}<thead><tr>{% for head in table.heads %}{% match head %}{% when Head::Words(words) | Head::Drawing(words) %}<th>{{ words }}</th>{% when Head::Number(words) %}<th class="num">{{ words }}</th>{% when Head::Bar %}<th class="barc"></th>{% endmatch %}{% endfor %}</tr></thead><tbody>{% for row in table.rows %}<tr>{% for cell in row %}<td class="{{ self.class(loop.index0) }}"{% if let Some(label) = self.label(loop.index0, cell) %} data-k="{{ label }}"{% endif %}>{% if once.holds(*loop.index0) && !cell.of.as_str().is_empty() %}–{% else if let Some(href) = cell.href %}<a href="{{ href }}">{{ cell.of }}</a>{% else %}{{ cell.of }}{% endif %}</td>{% endfor %}</tr>{% endfor %}</tbody></table>{% if !is_list %}</div>{% endif %}"#,
    ext = "html"
)]
struct Drawn<'a> {
    table: &'a Table<'a>,
    once: Once,
    is_list: bool,
}

impl Drawn<'_> {
    fn class(&self, column: &usize) -> &'static str {
        match self.table.heads.get(*column) {
            Some(Head::Number(_)) => "num",
            Some(Head::Drawing(_)) => "spark",
            Some(Head::Bar) => "barc",
            // a list has a name of any length in its first column, and words of a closed list in the others
            _ if self.is_list && *column > 0 => "w",
            _ => "w wrap",
        }
    }

    /// The name of a column beside its value where a row is a small list; the first cell is the name of the row, and an
    /// empty one has nothing to name.
    fn label(&self, column: &usize, cell: &Cell) -> Option<String> {
        let name = match self.table.heads.get(*column)? {
            Head::Words(name) | Head::Number(name) | Head::Drawing(name) => name,
            Head::Bar => return None,
        };
        let is_named = self.is_list && *column > 0 && !cell.of.as_str().is_empty();
        let mut rest = name.chars();
        let first = rest.next().filter(|_| is_named)?;
        Some(first.to_lowercase().chain(rest).collect())
    }
}

pub(super) struct Table<'a> {
    /// What the table lists, for a reader who does not see it.
    pub what: &'a str,
    pub heads: &'a [Head],
    pub rows: Vec<Vec<Cell>>,
}

impl Table<'_> {
    /// A table of things: on a narrow screen each row is a small list, with the name of the column beside each value. Every
    /// other table compares its rows, and scrolls sideways there.
    pub(super) fn list(&self) -> Html {
        self.drawn(true)
    }

    fn drawn(&self, is_list: bool) -> Html {
        let numbers = self
            .heads
            .iter()
            .enumerate()
            .filter_map(|(at, head)| match head {
                Head::Number(name) => Some((at, *name)),
                Head::Words(_) | Head::Drawing(_) | Head::Bar => None,
            });
        let cells = |at: usize| (self.rows.iter()).filter_map(move |row| Some(&row.get(at)?.of));
        Html::of(&Drawn {
            table: self,
            once: Once::of(numbers.map(|(at, name)| (at, name, cells(at)))),
            is_list,
        })
    }
}

/// The first `most` of `rows` that have their room on a page (docs/spec/web.md#first-rows), by the bytes of the name in
/// their first cell, which is that of a stranger.
pub(super) fn first(rows: Vec<Vec<Cell>>, most: usize) -> First<Vec<Cell>> {
    First::of(rows.into_iter(), most, |row| {
        row.first().map_or(0, Cell::bytes)
    })
}

/// The rows of a table of months that a page has room for, with a row for each of 6 kinds (docs/spec/web.md#speed).
const ROWS: usize = 96;

/// A table whose rows have a month each, the oldest first: of many months the newest ones, and the way to the file `csv`
/// with all of them.
pub(super) fn by_month(
    what: &str,
    heads: &[Head],
    mut rows: Vec<(String, Vec<Cell>)>,
    csv: Option<&str>,
) -> Html {
    let mut months: Vec<String> = rows.iter().map(|(month, _)| month.clone()).collect();
    months.dedup();
    let all = months.len();
    let of_one = rows.len().div_ceil(all.max(1)).max(1);
    let shown = NEWEST.min(ROWS / of_one).max(1);
    let first = months.into_iter().nth(all.saturating_sub(shown));
    rows.retain(|(month, _)| first.as_ref().is_none_or(|first| month >= first));
    let table = Table {
        what,
        heads,
        rows: rows.into_iter().map(|(_, cells)| cells).collect(),
    };
    match all > shown {
        true => newest(table.into(), (shown, all, "months", " of this page"), csv),
        false => table.into(),
    }
}

impl From<Table<'_>> for Html {
    fn from(table: Table<'_>) -> Html {
        table.drawn(false)
    }
}
