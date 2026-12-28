//! A table of a question: what a month is made of, a row for each kind, relay or target.

use askama::Template;

use crate::web::html::Html;

/// The head of a column.
#[derive(Clone, Copy)]
pub(super) enum Head {
    Words(&'static str),
    Number(&'static str),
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
    /// A number, and the page of what it counts.
    pub(super) fn counted(of: Html, href: String) -> Cell {
        Cell {
            of,
            href: Some(href),
        }
    }

    /// A name of a stranger or of this program, and its page.
    pub(super) fn name(name: &str, href: Option<String>) -> Cell {
        Cell {
            of: Html::text(&crate::web::fmt::visible(name)),
            href,
        }
    }
}

#[derive(Template)]
#[template(
    source = r#"<div class="scroll-x" tabindex="0" role="region" aria-label="{{ what }}"><table class="tbl dense"><thead><tr>{% for head in heads %}{% match head %}{% when Head::Words(words) %}<th>{{ words }}</th>{% when Head::Number(words) %}<th class="num">{{ words }}</th>{% endmatch %}{% endfor %}</tr></thead><tbody>{% for row in rows %}<tr>{% for cell in row %}<td{% if self.is_number(loop.index0) %} class="num"{% else %} class="w wrap"{% endif %}>{% if let Some(href) = cell.href %}<a href="{{ href }}">{{ cell.of }}</a>{% else %}{{ cell.of }}{% endif %}</td>{% endfor %}</tr>{% endfor %}</tbody></table></div>"#,
    ext = "html"
)]
pub(super) struct Table<'a> {
    /// What the table lists, for a reader who does not see it.
    pub what: &'a str,
    pub heads: &'a [Head],
    pub rows: Vec<Vec<Cell>>,
}

impl Table<'_> {
    fn is_number(&self, column: &usize) -> bool {
        matches!(self.heads.get(*column), Some(Head::Number(_)))
    }
}

impl From<Table<'_>> for Html {
    fn from(table: Table<'_>) -> Html {
        Html::of(&table)
    }
}
