//! The charts of the pages (docs/spec/web.md#charts), drawn by the server as SVG with classes and attributes only: the
//! stylesheet of the design system gives every colour, and no reader needs a script. A chart is its figure, a key and the
//! drawing, and its values as a table, which stands with those of the other charts in the fold "The numbers" of the page.
//!
//! Each form of a chart is drawn twice, for a wide and for a narrow box, and the stylesheet shows the one that fits. A
//! place along x is a percent of the plot, so a drawing grows with its box; a length in pixels that must hold (the
//! least width of a hatch, the room of a label) is worked out for the smallest box of its form.

mod axis;
mod bands;
mod columns;
mod cumulative;
mod draw;
mod health;
mod hit;
mod lines;
mod matrix;
mod meter;
mod multiples;
mod ranked;
mod spark;
mod stacked;
mod strips;
mod timeline;

use askama::Template;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use super::fmt;
use super::html::Html;
use super::state;
use crate::http::{Problem, params};
use axis::index;
use draw::{Drawing, Form, HATCH};

pub use axis::Axis;
pub use bands::{Band, Bands, Period, band_lines, bands};
pub use columns::columns;
pub use cumulative::{Cover, Curve, cumulative};
pub use health::{Day, Health, health_strip};
pub use lines::series;
pub use matrix::{Line, matrix};
pub use meter::{Part, Share, meter, meter_bar};
pub use multiples::{multiples, small};
pub use ranked::{Compared, Rank, Ranking, Under, Whole, ranked, ranked_over};
pub use spark::{Sparklines, sparklines};
pub use stacked::stacked;
pub use timeline::{Arrival, Rest, timeline};

/// A value of a chart, or why there is none. A number that is negative, infinite or no number is drawn as a gap too: a
/// chart states only what was counted.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Counted for its whole period.
    Whole(f64),
    /// Counted for a part of its period: a column is an outline, and beside a line it is a ring that the line does not
    /// reach.
    Part(f64, PartOf),
    /// Counted with low coverage: a hatched column with its height, and no point of a line, because the step to it is
    /// mostly the collector.
    Low(f64),
    /// No value, and the words that say why (`MissingWord::label`): a hatched band with no height, never a zero.
    None(&'static str),
}

/// The period of a value that is counted for a part of it, with the words that say which part.
#[derive(Clone, Debug, PartialEq)]
pub enum PartOf {
    /// It still runs: "until 09:14 UTC". A label says "so far".
    Running(String),
    /// It has ended: "9 of 24 hours counted". A label says "in part".
    Ended(String),
}

/// The words on a value that a chart cannot state.
const NO_NUMBER: &str = "no value";
const LOW: &str = "low coverage";

impl Value {
    /// The value of the period that still runs, with no word of when it was counted.
    pub fn so_far(value: f64) -> Value {
        Value::Part(value, PartOf::Running("so far".to_owned()))
    }

    /// The value as a chart draws it: a number from 0 on, else a gap.
    fn shown(&self) -> Value {
        match self {
            Value::Whole(v) | Value::Part(v, _) | Value::Low(v) if !v.is_finite() || *v < 0.0 => {
                Value::None(NO_NUMBER)
            }
            other => other.clone(),
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            Value::Whole(v) | Value::Part(v, _) | Value::Low(v) => Some(*v),
            Value::None(_) => None,
        }
    }

    /// The number of a point that a line may go through: a step to another one is mostly of what was counted.
    fn point(&self) -> Option<f64> {
        match self {
            Value::Whole(v) => Some(*v),
            Value::Part(..) | Value::Low(_) | Value::None(_) => None,
        }
    }

    /// The words of a label for a value of a part of its period.
    fn of_part(&self) -> Option<&'static str> {
        match self {
            Value::Part(_, PartOf::Running(_)) => Some("so far"),
            Value::Part(_, PartOf::Ended(_)) => Some("in part"),
            _ => None,
        }
    }

    /// The words beside the value.
    fn note(&self) -> Option<&str> {
        match self {
            Value::Whole(_) => None,
            Value::Part(_, PartOf::Running(words) | PartOf::Ended(words)) => Some(words),
            Value::Low(_) => Some(LOW),
            Value::None(words) => Some(words),
        }
    }
}

/// Whether "The numbers" of the charts of a page are open: `?tables=open` (docs/spec/web.md#technology).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tables {
    #[default]
    Closed,
    Open,
}

impl<S: Sync> FromRequestParts<S> for Tables {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Tables, Problem> {
        let open = params::pairs(parts.uri.query().unwrap_or_default())?
            .iter()
            .any(|(name, value)| name == "tables" && value == "open");
        Ok(if open { Tables::Open } else { Tables::Closed })
    }
}

/// A chart where it stands, and its values as a table for the fold "The numbers" of its page.
#[derive(Clone, Debug, Default)]
pub struct Chart {
    pub figure: Html,
    pub numbers: Html,
}

/// What every chart has around its drawing.
#[derive(Clone, Debug)]
pub struct Frame<'a> {
    /// The name of this chart in its page, `months`: no other element has it.
    pub id: &'a str,
    /// What the chart shows, in words: the name of the drawing for a reader who does not see it.
    pub what: &'a str,
    /// The narrow form alone, in every box: the chart stands beside another one, or its page has no bytes for two forms.
    pub is_narrow: bool,
}

/// The two axes of a chart.
#[derive(Clone, Debug)]
pub struct Plot<'a> {
    pub x: Axis,
    /// What the periods of x are, "Insert day": the first column of the numbers.
    pub period: &'a str,
    /// What is counted, "events": the words over the drawing and in the head of the numbers.
    pub unit: &'a str,
}

impl Plot<'_> {
    /// The unit beside the value `v`: "1 relay".
    fn unit_of(&self, v: f64) -> &str {
        let one = self.unit.strip_suffix('s');
        one.filter(|_| (v - 1.0).abs() < f64::EPSILON)
            .unwrap_or(self.unit)
    }
}

/// One named series of a chart: a line, a small chart, a part of a stack.
#[derive(Clone, Debug)]
pub struct Series<'a> {
    pub name: &'a str,
    pub values: Vec<Value>,
}

/// A series as a chart draws it and as its numbers print it: its name, and one value for each period.
type Column = (String, Vec<Value>);

/// The columns of `series`, and their periods: as many as the longest one has.
fn named(series: &[Series<'_>]) -> (Vec<Column>, usize) {
    let n = series.iter().map(|s| s.values.len()).max().unwrap_or(0);
    let columns = series
        .iter()
        .map(|s| (fmt::visible(s.name), shown(&s.values, n)))
        .collect();
    (columns, n)
}

/// The values of a chart as it draws them, `n` of them.
fn shown(values: &[Value], n: usize) -> Vec<Value> {
    let known = values.iter().map(Value::shown);
    known
        .chain(std::iter::repeat(Value::None(NO_NUMBER)))
        .take(n)
        .collect()
}

/// "The numbers": what the marks say, as a table.
#[derive(Template)]
#[template(path = "chart-numbers.html")]
struct Numbers<'a> {
    id: &'a str,
    what: &'a str,
    head: Vec<Head>,
    rows: Vec<Vec<Cell>>,
}

/// The head of a column of words, or of numbers.
enum Head {
    Words(String),
    Number(String),
}

enum Cell {
    /// A period, an instant, a word of a closed list.
    Text(String),
    /// A name of any length, and the rows that are of it: those below the first have no cell for it.
    Name(String, usize),
    Number(String),
    /// A number with its unit.
    Quantity(Html),
    /// In the place of a number: why there is none.
    Missing(&'static str),
    Note(String),
    /// The hatch over so many columns, and its words.
    Gap(usize, &'static str),
}

fn unrecorded(row: &[Cell]) -> bool {
    row.iter().any(|cell| matches!(cell, Cell::Gap(..)))
}

fn table(frame: &Frame<'_>, head: Vec<Head>, rows: Vec<Vec<Cell>>) -> Html {
    Html::of(&Numbers {
        id: frame.id,
        what: frame.what,
        head,
        rows,
    })
}

/// The table of the values of `columns`: a row for each period, with the words of its values at its end.
fn numbers(frame: &Frame<'_>, plot: &Plot<'_>, n: usize, columns: &[Column]) -> Html {
    let (head, rows) = numbers_of(plot, n, columns);
    table(frame, head, rows)
}

/// The head and the rows of `numbers`.
fn numbers_of(plot: &Plot<'_>, n: usize, columns: &[Column]) -> (Vec<Head>, Vec<Vec<Cell>>) {
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for k in 0..n {
        let mut row = vec![Cell::Text(plot.x.key(k))];
        let mut words: Vec<&str> = Vec::new();
        if let Some(why) = silent(columns, k) {
            row.push(Cell::Gap(columns.len(), why));
        } else {
            for value in columns.iter().filter_map(|(_, values)| values.get(k)) {
                row.push(match value {
                    Value::None(words) => Cell::Missing(words),
                    Value::Whole(v) | Value::Part(v, _) | Value::Low(v) => Cell::Number(number(*v)),
                });
                let note = value.number().and_then(|_| value.note());
                words.extend(note.filter(|note| !words.contains(note)));
            }
        }
        rows.push(row);
        notes.push(words.join("; "));
    }
    let mut head = vec![Head::Words(plot.x.head(plot.period))];
    head.extend(columns.iter().map(|(name, _)| Head::Number(name.clone())));
    if notes.iter().any(|note| !note.is_empty()) {
        head.push(Head::Words("Note".to_owned()));
        for (row, note) in rows.iter_mut().zip(notes) {
            match row.last_mut() {
                Some(Cell::Gap(columns, _)) => *columns += 1,
                _ => row.push(Cell::Note(note)),
            }
        }
    }
    (head, rows)
}

/// The numbers of `series`, each with columns of words beside its values: `heads` for each series, and for each period a cell
/// of each head.
pub fn numbers_beside(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    series: &[Series<'_>],
    (heads, cells): (&[String], &[Vec<Vec<String>>]),
) -> Html {
    let (mut columns, n) = named(series);
    if let [(name, _)] = columns.as_mut_slice() {
        plot.unit.clone_into(name);
    }
    let (mut head, mut rows) = numbers_of(plot, n, &columns);
    // from the last one on, so that the places of the others hold
    for (at, cells) in cells.iter().enumerate().rev() {
        let after = at + 2;
        head.splice(after..after, heads.iter().cloned().map(Head::Number));
        for (k, row) in rows.iter_mut().enumerate() {
            if let Some(Cell::Gap(columns, _)) = row.last_mut() {
                *columns += heads.len();
                continue;
            }
            let mut own = cells.get(k).cloned().unwrap_or_default();
            own.resize(heads.len(), String::new());
            row.splice(after..after, own.into_iter().map(Cell::Number));
        }
    }
    table(frame, head, rows)
}

/// The reason why no column has a value in period `k`.
fn silent(columns: &[Column], k: usize) -> Option<&'static str> {
    let mut why = None;
    for (_, values) in columns {
        match values.get(k) {
            Some(Value::None(words)) => why = why.or(Some(*words)),
            _ => return None,
        }
    }
    why
}

/// The partial of every chart, the key and the drawing in its forms, with its numbers beside it.
fn figure(key: Html, body: Html, numbers: Html) -> Chart {
    #[derive(Template)]
    #[template(
        source = r#"<figure class="chart">{{ key }}{{ body }}</figure>"#,
        ext = "html"
    )]
    struct Figure {
        key: Html,
        body: Html,
    }
    Chart {
        figure: Html::of(&Figure { key, body }),
        numbers,
    }
}

/// The key: each form of a mark with its words. Nothing for a chart that names its marks beside them.
fn key(frame: &Frame<'_>, parts: Vec<(Form, String)>) -> Html {
    #[derive(Template)]
    #[template(path = "chart-key.html")]
    struct Key<'a> {
        id: &'a str,
        parts: Vec<(Form, String)>,
    }
    if parts.is_empty() {
        return Html::default();
    }
    Html::of(&Key {
        id: frame.id,
        parts,
    })
}

/// The hatches of `drawings` that no words in a drawing name, each once, as parts of a key.
fn hatches<'a>(drawings: impl IntoIterator<Item = &'a Drawing>) -> Vec<(Form, String)> {
    let mut words: Vec<&'static str> = Vec::new();
    for unnamed in drawings.into_iter().flat_map(|d| &d.unnamed) {
        if !words.contains(unnamed) {
            words.push(unnamed);
        }
    }
    words.iter().map(|w| (HATCH, (*w).to_owned())).collect()
}

/// A drawing, its name, and the words over it: what its y axis counts.
struct Panel {
    what: String,
    above: Html,
    drawing: Drawing,
}

/// A form of a chart with one drawing, which has the name of the chart.
fn single(frame: &Frame<'_>, above: Html, drawing: Drawing) -> Vec<Panel> {
    vec![Panel {
        what: frame.what.to_owned(),
        above,
        drawing,
    }]
}

/// The wide and the narrow form of a chart: drawings under each other on one x axis, whose words stand under them.
fn both(frame: &Frame<'_>, [wide, narrow]: [Vec<Panel>; 2], below: &Html) -> Html {
    #[derive(Template)]
    #[template(path = "chart-forms.html")]
    struct Forms<'a> {
        /// The class of the form, and the words and the SVG of each drawing.
        forms: Vec<(&'static str, Vec<(Html, Html)>)>,
        below: &'a Html,
    }
    let form = |class, side: &str, panels: Vec<Panel>| {
        let drawings = panels.into_iter().enumerate().map(|(i, panel)| {
            let id = format!("{}{side}{i}", frame.id);
            let svg = panel.drawing.svg(frame, &id, &panel.what);
            (panel.above, svg)
        });
        (class, drawings.collect())
    };
    let forms = if frame.is_narrow {
        vec![form("", "n", narrow)]
    } else {
        vec![form("chart-w", "w", wide), form("chart-n", "n", narrow)]
    };
    Html::of(&Forms { forms, below })
}

/// The figure of a chart on two axes. `parts` is the start of its key, before the hatches.
fn plotted(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    mut parts: Vec<(Form, String)>,
    forms: [Drawing; 2],
    numbers: Html,
) -> Chart {
    parts.extend(hatches(&forms));
    let forms = forms.map(|drawing| single(frame, drawing.above(plot.unit), drawing));
    let below = plot.x.words(plot.period);
    figure(key(frame, parts), both(frame, forms, &below), numbers)
}

/// In place of a drawing that has nothing to draw: an empty plot would read as zero.
fn message(lead: &str, words: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<div class="ch-field in"><div class="ch-msg"><b>{{ lead }}</b><span>{{ words }}</span></div></div>"#,
        ext = "html"
    )]
    struct Message<'a> {
        lead: &'a str,
        words: &'a str,
    }
    Html::of(&Message { lead, words })
}

/// In place of a chart over time with one value (docs/spec/web.md#one-point): the number with its period, for one mark in half
/// a page says less. With one period and no value the reason stands there. `None`: there is something to compare.
fn alone(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value], numbers: &Html) -> Option<Chart> {
    #[derive(Template)]
    #[template(
        source = r#"<p class="also"><span><span class="sr">{{ what }}: </span><b>{{ value }}</b> {{ words }}</span></p>"#,
        ext = "html"
    )]
    struct Alone<'a> {
        what: &'a str,
        value: Html,
        words: Html,
    }
    if !plot.x.has_newest() {
        return None;
    }
    let mut known = (values.iter().enumerate()).filter_map(|(k, v)| Some((k, v, v.number()?)));
    let (value, words) = match (known.next(), known.next()) {
        (Some((k, value, v)), None) => {
            let mut why: Vec<&str> = Vec::new();
            for none in values.iter().filter(|v| v.number().is_none()) {
                why.extend(none.note().filter(|words| !why.contains(words)));
            }
            let rest = (!why.is_empty()).then(|| format!("the rest: {}", why.join(", ")));
            let words = [plot.x.said(k)].into_iter();
            let words = words.chain(value.note().map(str::to_owned)).chain(rest);
            let value = fmt::said(&format!("{} {}", number(v), plot.unit_of(v)));
            (value, words.collect::<Vec<_>>().join(" · "))
        }
        (None, _) if let [none] = values => {
            let why = none.note().unwrap_or(NO_NUMBER);
            (state::unknown(why), plot.x.said(0))
        }
        _ => return None,
    };
    let figure = Html::of(&Alone {
        what: frame.what,
        value,
        words: fmt::said(&words),
    });
    Some(Chart {
        figure,
        numbers: numbers.clone(),
    })
}

/// In place of a chart of no period at all.
fn nothing(frame: &Frame<'_>) -> Chart {
    let words = format!(
        "{}: the question names no day or month that is over.",
        frame.what
    );
    figure(
        Html::default(),
        message("No period to draw.", &words),
        Html::default(),
    )
}

/// In place of a chart whose document has no row, or only zeros.
fn no_rows(frame: &Frame<'_>) -> Chart {
    let words = format!("{}: the document counts nothing.", frame.what);
    figure(
        Html::default(),
        message("Nothing to draw.", &words),
        Html::default(),
    )
}

/// A number of a chart in full: a count with its thousands; else two decimals, or two digits of a number too small for
/// them, so that it never reads as zero.
fn number(v: f64) -> String {
    let (whole, part) = (v.trunc(), v.fract());
    if part == 0.0 {
        return fmt::count(fmt::whole(whole));
    }
    if v < 0.01 {
        let digits = format!("{v:.1e}");
        let places = digits
            .split_once("e-")
            .and_then(|(_, e)| e.parse::<usize>().ok());
        return format!("{v:.*}", places.map_or(2, |p| p + 1));
    }
    let text = format!("{v:.2}");
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let whole = fmt::count(whole.parse().unwrap_or_default());
    match part.trim_end_matches('0') {
        "" => whole,
        part => format!("{whole}.{part}"),
    }
}

/// The runs of periods with no value, `first..=last`, each with its one reason.
fn gaps(
    n: usize,
    reason: impl Fn(usize) -> Option<&'static str>,
) -> Vec<(usize, usize, &'static str)> {
    let mut runs: Vec<(usize, usize, &'static str)> = Vec::new();
    for k in 0..n {
        let Some(why) = reason(k) else { continue };
        match runs.last_mut() {
            Some((_, last, words)) if *last + 1 == k && *words == why => *last = k,
            _ => runs.push((k, k, why)),
        }
    }
    runs
}

/// Draws the runs of periods in which no column has a value, from `top` on.
fn draw_gaps(drawing: &mut Drawing, columns: &[Column], n: usize, (top, height): (f64, f64)) {
    for (first, last, words) in gaps(n, |k| silent(columns, k)) {
        let span = (index(first) / index(n), index(last + 1) / index(n));
        drawing.gap(span, top, height, words);
    }
}

/// The periods `first..=last` in words.
fn run(plot: &Plot<'_>, first: usize, last: usize) -> String {
    if first == last {
        plot.x.key(first)
    } else {
        format!("{} to {}", plot.x.key(first), plot.x.key(last))
    }
}
