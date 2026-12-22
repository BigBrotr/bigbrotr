//! Sparklines: a line of 112 by 22 px beside a value, in a table cell or a tile, from 0.

use askama::Template;

use super::axis::index;
use super::draw::{Px, trimmed};
use super::{Frame, Plot, Value, gaps, numbers, shown, silent};
use crate::web::fmt;
use crate::web::html::Html;

const WIDTH: f64 = 112.0;
const HEIGHT: f64 = 22.0;

/// The small lines of one list, in its order, and "The numbers" of all of them as one table: a column for each line.
#[derive(Clone, Debug)]
pub struct Sparklines {
    pub lines: Vec<Html>,
    pub numbers: Html,
}

#[derive(Template)]
#[template(path = "chart-spark.html")]
struct Spark<'a> {
    id: &'a str,
    row: usize,
    what: &'a str,
    name: &'a str,
    paths: Vec<String>,
    /// The first pixel and the width of each hatch, and its words.
    gaps: Vec<(Px, Px, &'static str)>,
    /// The last value, where it is the last period.
    last: Option<(Px, Px)>,
}

/// One small line per row, each with a scale of its own. A row is its name (a relay, a figure) and its values.
pub fn sparklines(frame: &Frame<'_>, plot: &Plot<'_>, rows: &[(&str, Vec<Value>)]) -> Sparklines {
    let n = rows
        .iter()
        .map(|(_, values)| values.len())
        .max()
        .unwrap_or(0);
    let columns: Vec<(String, Vec<Value>)> = rows
        .iter()
        .map(|(name, values)| (fmt::visible(name), shown(values, n)))
        .collect();
    let lines = columns
        .iter()
        .enumerate()
        .map(|(row, column)| Html::of(&spark(frame, row, column, n)))
        .collect();
    Sparklines {
        lines,
        numbers: numbers(frame, plot, n, &columns),
    }
}

fn spark<'a>(
    frame: &Frame<'a>,
    row: usize,
    column: &'a (String, Vec<Value>),
    n: usize,
) -> Spark<'a> {
    let (name, values) = column;
    let most = values.iter().filter_map(Value::point).fold(0.0, f64::max);
    let top = if most > 0.0 { most * 1.1 } else { 1.0 };
    // one value alone stands at the end of the line, where the last one stands
    let step = (WIDTH - 6.0) / index(n.saturating_sub(1).max(1));
    let x = |k: f64| if n == 1 { WIDTH - 4.0 } else { 2.0 + k * step };
    let y = |v: f64| HEIGHT - 2.0 - v / top * (HEIGHT - 5.0);
    let points: Vec<(usize, f64)> = values
        .iter()
        .enumerate()
        .filter_map(|(k, v)| v.point().map(|v| (k, v)))
        .collect();
    let paths = points
        .chunk_by(|a, b| a.0 + 1 == b.0)
        .map(|run| {
            let mut places: Vec<String> = run
                .iter()
                .map(|(k, v)| format!("{} {}", trimmed(x(index(*k)), 1), trimmed(y(*v), 2)))
                .collect();
            if let [only] = places.as_slice() {
                places.push(only.clone());
            }
            format!("M{}", places.join(" L"))
        })
        .collect();
    let silent = |k: usize| match values.get(k) {
        Some(Value::Low(_)) => Some(super::LOW),
        _ => silent(std::slice::from_ref(column), k),
    };
    let gaps = gaps(n, silent)
        .into_iter()
        .map(|(first, last, words)| {
            let from = if first == 0 {
                0.0
            } else {
                x(index(first) - 0.5).round()
            };
            let to = if last + 1 == n {
                WIDTH
            } else {
                x(index(last) + 0.5).round()
            };
            // at least two strokes of the hatch: at the end of the line it may pass the edge of the box, which has room
            (Px(from), Px((to - from).max(10.0)), words)
        })
        .collect();
    let last = points
        .last()
        .filter(|(k, _)| k + 1 == n)
        .map(|(k, v)| (Px(x(index(*k))), Px(y(*v))));
    Spark {
        id: frame.id,
        row,
        what: frame.what,
        name,
        paths,
        gaps,
        last,
    }
}
