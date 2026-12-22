//! The charts of the pages (docs/spec/web.md#charts), drawn by the server as SVG with classes and attributes only: the
//! stylesheet of the design system gives every colour, and no reader needs a script. A chart is one `Html`: its key,
//! the drawing, "The numbers" as a table, and the source line.
//!
//! Each form of a chart is drawn twice, for a wide and for a narrow box, and the stylesheet shows the one that fits. A
//! place along x is a percent of the plot, so a drawing grows with its box; a length in pixels that must hold (the
//! least width of a hatch, the room of a label) is worked out for the smallest box of its form.

mod axis;
mod columns;
mod draw;
mod lines;
mod meter;
mod spark;

use askama::Template;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use super::blocks::Source;
use super::fmt;
use super::html::Html;
use crate::http::{Problem, params};
use draw::{Across, Anchor, Drawing, Mark};

pub use axis::Axis;
pub use columns::columns;
pub use lines::{Line, series};
pub use meter::{Part, Share, meter, meter_bar};
pub use spark::{Sparklines, sparklines};

/// A value of a chart, or why there is none. A number that is negative, infinite or no number is drawn as a gap too: a
/// chart states only what was counted.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Counted for its whole period.
    Whole(f64),
    /// Counted for a part of its period, with the words that say which: "until 09:14 UTC". A column is an outline.
    Part(f64, String),
    /// Counted with low coverage: a hatched column with its height, and no point of a line, because the step to it is
    /// mostly the collector.
    Low(f64),
    /// No value, and the words that say why (`state::label`): a hatched band with no height, never a zero.
    None(&'static str),
}

/// The words on a value that a chart cannot state.
const NO_NUMBER: &str = "no value";
const LOW: &str = "low coverage";

impl Value {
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

    /// The number of a point that a line may go through.
    fn point(&self) -> Option<f64> {
        match self {
            Value::Whole(v) | Value::Part(v, _) => Some(*v),
            Value::Low(_) | Value::None(_) => None,
        }
    }

    /// The words beside the value.
    fn note(&self) -> Option<&str> {
        match self {
            Value::Whole(_) => None,
            Value::Part(_, words) => Some(words),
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

/// What every chart has around its drawing.
#[derive(Clone, Debug)]
pub struct Frame<'a> {
    /// The name of this chart in its page, `months`: no other element has it.
    pub id: &'a str,
    /// What the chart shows, in words: the name of the drawing for a reader who does not see it.
    pub what: &'a str,
    pub source: Source,
    pub tables: Tables,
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

/// "The numbers": the values of the marks as a table, one row for each period or part.
#[derive(Template)]
#[template(path = "chart-numbers.html")]
struct Numbers<'a> {
    id: &'a str,
    open: bool,
    head: Vec<String>,
    /// The last column of `head` holds the words of the values.
    noted: bool,
    rows: Vec<Row>,
}

enum Row {
    /// The key, the cells, the words.
    Values(String, Vec<Cell>, String),
    /// A period with no value: the hatch and its words.
    Gap(String, &'static str),
}

enum Cell {
    Number(String),
    Share(Html),
    Words(&'static str),
}

/// The table of the values of `columns`, each a name and one value per period.
fn numbers(frame: &Frame<'_>, plot: &Plot<'_>, n: usize, columns: &[(String, Vec<Value>)]) -> Html {
    let mut noted = false;
    let rows = (0..n)
        .map(|k| {
            let at: Vec<&Value> = columns
                .iter()
                .filter_map(|(_, values)| values.get(k))
                .collect();
            if let Some(words) = silent(columns, k) {
                return Row::Gap(plot.x.key(k), words);
            }
            let words: Vec<&str> = at
                .iter()
                .filter(|v| v.number().is_some())
                .filter_map(|v| v.note())
                .collect();
            noted |= !words.is_empty();
            let cells = at
                .iter()
                .map(|v| match v {
                    Value::None(words) => Cell::Words(words),
                    Value::Whole(v) | Value::Part(v, _) | Value::Low(v) => Cell::Number(number(*v)),
                })
                .collect();
            Row::Values(plot.x.key(k), cells, words.join("; "))
        })
        .collect();
    let mut head = vec![plot.x.head(plot.period)];
    head.extend(columns.iter().map(|(name, _)| name.clone()));
    head.extend(noted.then(|| "Note".to_owned()));
    Html::of(&Numbers {
        id: frame.id,
        open: frame.tables == Tables::Open,
        head,
        noted,
        rows,
    })
}

/// The reason why no column has a value in period `k`.
fn silent(columns: &[(String, Vec<Value>)], k: usize) -> Option<&'static str> {
    let mut why = None;
    for (_, values) in columns {
        match values.get(k) {
            Some(Value::None(words)) => why = why.or(Some(*words)),
            _ => return None,
        }
    }
    why
}

/// The values of a chart as it draws them, each list `n` long.
fn shown(values: &[Value], n: usize) -> Vec<Value> {
    let known = values.iter().map(Value::shown);
    known
        .chain(std::iter::repeat(Value::None(NO_NUMBER)))
        .take(n)
        .collect()
}

#[derive(Template)]
#[template(path = "chart.html")]
struct Figure<'a> {
    id: &'a str,
    what: &'a str,
    /// The words of the hatches that no words in a drawing name.
    key: Vec<&'static str>,
    /// The wide form, then the narrow one.
    forms: [Drawing; 2],
    above: String,
    below: Html,
    numbers: Html,
    source: Html,
}

/// The figure of a chart on two axes.
fn figure(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    n: usize,
    forms: [Drawing; 2],
    numbers: Html,
) -> Html {
    let mut key: Vec<&'static str> = Vec::new();
    for words in forms.iter().flat_map(|form| &form.unnamed) {
        if !key.contains(words) {
            key.push(words);
        }
    }
    let mut above = plot.unit.to_owned();
    if let Some(scale) = forms
        .first()
        .map(|form| form.scale)
        .filter(|s| !s.is_empty())
    {
        above = format!("{above}; {scale}");
    }
    Html::of(&Figure {
        id: frame.id,
        what: frame.what,
        key,
        forms,
        above,
        below: plot.x.words(plot.period, n),
        numbers,
        source: frame.source.clone().into(),
    })
}

/// In place of a chart of no period at all: an empty plot would read as zero.
fn nothing(frame: &Frame<'_>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<figure class="chart"><div class="ch-field in"><div class="ch-msg"><b>No period to draw.</b><span>{{ what }}: the question names no day or month that is over.</span></div></div>{{ source }}</figure>"#,
        ext = "html"
    )]
    struct Nothing<'a> {
        what: &'a str,
        source: Html,
    }
    Html::of(&Nothing {
        what: frame.what,
        source: frame.source.clone().into(),
    })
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
