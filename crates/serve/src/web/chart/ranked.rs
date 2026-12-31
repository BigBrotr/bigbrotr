//! A ranked list: a table with a bar for each share, so it is its own numbers.

use askama::Template;

use super::draw::Pc;
use super::{Chart, Frame, figure, no_rows};
use crate::web::fmt;
use crate::web::html::Html;

/// The rows of a ranked list at most (docs/spec/web.md#charts).
const ROWS: usize = 20;

/// What a ranked list ranks: the parts of a whole, all of them.
#[derive(Clone, Copy, Debug)]
pub struct Ranking<'a> {
    /// The head of the names: "Family".
    pub things: &'a str,
    /// The head of the values: "Events".
    pub unit: &'a str,
    /// The words for one row and for many: the last row, "5 more families", has those that the list does not show.
    pub names: [&'static str; 2],
    /// The rows that the list shows, 20 at most.
    pub rows: usize,
}

/// A row, in the order of the document.
#[derive(Clone, Copy, Debug)]
pub struct Rank<'a> {
    pub name: &'a str,
    /// The page of the thing: a path of this site.
    pub link: Option<&'a str>,
    /// What `value` counts: a path of this site.
    pub counted: Option<&'a str>,
    pub value: u64,
}

/// A share as a bar on a ground of 100 %, for the cell of a table that has its number beside it.
fn share_bar(share: f64) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<svg class="ch ch-rankbar" width="100%" height="8" aria-hidden="true"><rect width="100%" height="8" class="track-r"/><rect width="{{ share }}" height="8" class="bar"/></svg>"#,
        ext = "html"
    )]
    struct Bar {
        share: Pc,
    }
    Html::of(&Bar { share: Pc(share) })
}

/// The rows in their order, each with its position, its value and its share with a bar.
pub fn ranked(frame: &Frame<'_>, ranking: &Ranking<'_>, rows: &[Rank<'_>]) -> Chart {
    #[derive(Template)]
    #[template(path = "chart-ranked.html")]
    struct Ranked<'a> {
        id: &'a str,
        what: &'a str,
        ranking: &'a Ranking<'a>,
        rows: Vec<Row<'a>>,
    }
    struct Row<'a> {
        /// The position; none for the last row, of those that are not shown.
        at: Option<u64>,
        name: String,
        link: Option<&'a str>,
        counted: Option<&'a str>,
        value: String,
        share: Html,
        bar: Html,
    }
    if rows.is_empty() {
        return no_rows(frame);
    }
    let shown = rows.get(..ranking.rows.min(ROWS)).unwrap_or(rows);
    let sum = |rows: &[Rank<'_>]| {
        rows.iter()
            .fold(0_u64, |sum, row| sum.saturating_add(row.value))
    };
    let more = rows.get(shown.len()..).unwrap_or_default();
    let whole = sum(rows);
    let last = (!more.is_empty()).then(|| {
        let [one, many] = ranking.names;
        let words = if more.len() == 1 { one } else { many };
        let count = fmt::count(fmt::Whole::whole(&more.len()));
        (format!("{count} more {words}"), sum(more))
    });
    let row = |value: u64| Row {
        at: None,
        name: String::new(),
        link: None,
        counted: None,
        value: fmt::count(value),
        share: fmt::share(fmt::ratio(value, whole)),
        bar: share_bar(fmt::ratio(value, whole)),
    };
    let named = shown.iter().zip(1..).map(|(rank, at)| Row {
        at: Some(at),
        name: fmt::visible(rank.name),
        link: rank.link,
        counted: rank.counted,
        ..row(rank.value)
    });
    let list = Ranked {
        id: frame.id,
        what: frame.what,
        ranking,
        rows: named
            .chain(last.map(|(name, value)| Row { name, ..row(value) }))
            .collect(),
    };
    figure(Html::default(), Html::of(&list), Html::default())
}
