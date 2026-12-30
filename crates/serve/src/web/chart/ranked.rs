//! A ranked list: a table with a bar for each share, so it is its own numbers.

use askama::Template;

use super::draw::Pc;
use super::{Cell, Chart, Frame, Head, figure, no_rows, table};
use crate::web::fmt;
use crate::web::html::Html;

/// The rows of a ranked list at most (docs/spec/web.md#charts).
const ROWS: usize = 20;

/// What a ranked list ranks, and what its shares are of.
#[derive(Clone, Copy, Debug)]
pub struct Ranking<'a> {
    /// The head of the names: "Family".
    pub things: &'a str,
    /// The head of the values: "Events".
    pub unit: &'a str,
    pub whole: Whole,
    /// The rows that the list shows, 20 at most.
    pub rows: usize,
    pub compared: Compared<'a>,
}

/// What the last column says of the period before, `2026-10`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compared<'a> {
    /// There is no such column.
    Nothing,
    /// The places that a row moved since this period.
    Position(&'a str),
    /// The change of its value on this period.
    Value(&'a str),
}

/// What the shares of a ranked list are of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whole {
    /// The rows are its parts, all of them: the last row, "5 more families", has those that the list does not show. The
    /// words for one row and for many.
    Parts([&'static str; 2]),
    /// The rows overlap ("70.8 % of the events are also on nos.lol"), so they leave nothing that a row could state.
    Overlap(u64),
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
    /// Its position, from 1 on, or its value in the period before, as the list compares them; none for a new row.
    pub before: Option<u64>,
}

/// The rows in their order, each with its position, its value, its share with a bar, and what `Compared` says.
pub fn ranked(frame: &Frame<'_>, ranking: &Ranking<'_>, rows: &[Rank<'_>]) -> Chart {
    ranked_over(frame, ranking, rows, &Under::default())
}

/// A share as a bar on a ground of 100 %, for the cell of a table that has its number beside it.
pub fn share_bar(share: f64) -> Html {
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

/// The numbers under a list, with the rows that it folds into the others: a name and one count for each head.
#[derive(Clone, Debug, Default)]
pub struct Under<'a> {
    pub heads: &'a [&'a str],
    pub rows: Vec<(&'a str, Vec<u64>)>,
}

/// `ranked` with `under` below it.
pub fn ranked_over(
    frame: &Frame<'_>,
    ranking: &Ranking<'_>,
    rows: &[Rank<'_>],
    under: &Under<'_>,
) -> Chart {
    #[derive(Template)]
    #[template(path = "chart-ranked.html")]
    struct Ranked<'a> {
        id: &'a str,
        what: &'a str,
        ranking: &'a Ranking<'a>,
        /// The head of the last column: its words and the period.
        since: Option<(&'static str, &'a str)>,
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
        compared: Html,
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
    let (whole, last) = match ranking.whole {
        Whole::Parts([one, many]) => {
            let words = if more.len() == 1 { one } else { many };
            let name = format!(
                "{} more {words}",
                fmt::count(fmt::Whole::whole(&more.len()))
            );
            (sum(rows), (!more.is_empty()).then(|| (name, sum(more))))
        }
        Whole::Overlap(whole) => (whole, None),
    };
    let row = |value: u64| Row {
        at: None,
        name: String::new(),
        link: None,
        counted: None,
        value: fmt::count(value),
        share: fmt::share(fmt::ratio(value, whole)),
        bar: share_bar(fmt::ratio(value, whole)),
        compared: Html::default(),
    };
    let named = shown.iter().zip(1..).map(|(rank, at)| Row {
        at: Some(at),
        name: fmt::visible(rank.name),
        link: rank.link,
        counted: rank.counted,
        compared: compared(ranking.compared, at, rank),
        ..row(rank.value)
    });
    let list = Ranked {
        id: frame.id,
        what: frame.what,
        ranking,
        since: match ranking.compared {
            Compared::Nothing => None,
            Compared::Position(period) => Some(("Moved since", period)),
            Compared::Value(period) => Some(("Change on", period)),
        },
        rows: named
            .chain(last.map(|(name, value)| Row { name, ..row(value) }))
            .collect(),
    };
    let under = if under.rows.is_empty() {
        Html::default()
    } else {
        let heads = under
            .heads
            .iter()
            .map(|head| Head::Number((*head).to_owned()));
        let head = std::iter::once(Head::Words(ranking.things.to_owned())).chain(heads);
        let cells = under.rows.iter().map(|(name, counts)| {
            let counts = counts.iter().map(|n| Cell::Number(fmt::count(*n)));
            std::iter::once(Cell::Text(fmt::visible(name)))
                .chain(counts)
                .collect()
        });
        // the list has the id of its own numbers
        let all = Frame {
            id: &format!("{}-all", frame.id),
            what: frame.what,
            is_narrow: false,
        };
        table(&all, head.collect(), cells.collect())
    };
    figure(Html::default(), Html::of(&list), under)
}

/// Against the period before: "+2" for a row at position 3 that was at 5, or the change of its value.
fn compared(with: Compared<'_>, at: u64, rank: &Rank<'_>) -> Html {
    match (with, rank.before) {
        (Compared::Nothing, _) => Html::default(),
        (_, None) => Html::text("new"),
        (Compared::Value(period), Some(before)) => fmt::change(rank.value, before, period),
        (Compared::Position(_), Some(before)) => Html::text(&match before.abs_diff(at) {
            0 => "same".to_owned(),
            places if before > at => format!("+{places}"),
            places => format!("−{places}"),
        }),
    }
}
