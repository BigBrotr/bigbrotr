//! Sparklines, the small series of the pages: a line of 112 by 22 px from 0, beside a value in a tile or a table cell.

use askama::Template;

use super::axis::index;
use super::draw::{HATCH_MIN, Px, trimmed};
use super::hit::have_targets;
use super::{Column, Frame, LOW, Plot, Series, Value, gaps, named, number, numbers, run, silent};
use crate::web::html::Html;

const WIDTH: f64 = 112.0;
const HEIGHT: f64 = 22.0;
/// The height of 0.
const FLOOR: f64 = 20.0;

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
    /// Periods with no value, over the whole height.
    hatches: Vec<Hatch>,
    /// Periods with low coverage, as high as their value.
    lows: Vec<Hatch>,
    /// The last value, where it is the last period; true for one of a part of it, which no line reaches.
    last: Option<(Px, Px, bool)>,
}

struct Hatch {
    x: Px,
    width: Px,
    y: Px,
    height: Px,
    /// The words under a pointer.
    title: Option<String>,
}

/// One small line for each series, with a scale of its own: a tile, or a row of a list. The last value has its mark.
pub fn sparklines(frame: &Frame<'_>, plot: &Plot<'_>, series: &[Series<'_>]) -> Sparklines {
    let (columns, n) = named(series);
    let has_words = have_targets(columns.len(), n);
    let lines = columns
        .iter()
        .enumerate()
        .map(|(row, column)| Html::of(&spark(frame, plot, row, column, (n, has_words))))
        .collect();
    Sparklines {
        lines,
        numbers: numbers(frame, plot, n, &columns),
    }
}

fn spark<'a>(
    frame: &Frame<'a>,
    plot: &Plot<'_>,
    row: usize,
    column: &'a Column,
    (n, has_words): (usize, bool),
) -> Spark<'a> {
    let (name, values) = column;
    let most = values.iter().filter_map(Value::number).fold(0.0, f64::max);
    let top = if most > 0.0 { most * 1.1 } else { 1.0 };
    // one value alone stands at the end of the line, where the last one stands
    let step = (WIDTH - 6.0) / index(n.saturating_sub(1).max(1));
    let x = |k: f64| if n == 1 { WIDTH - 4.0 } else { 2.0 + k * step };
    let y = |v: f64| FLOOR - v / top * (HEIGHT - 5.0);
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
    // at least two strokes of the hatch: at the end of the line it may pass the edge of the box, which has room
    let across = |first: usize, last: usize| {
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
        (Px(from), Px((to - from).max(HATCH_MIN)))
    };
    let empty = gaps(n, |k| silent(std::slice::from_ref(column), k));
    let empty = empty.into_iter().map(|(first, last, words)| {
        let (x, width) = across(first, last);
        Hatch {
            x,
            width,
            y: Px(1.0),
            height: Px(FLOOR - 1.0),
            title: has_words.then(|| format!("{words} · {}", run(plot, first, last))),
        }
    });
    let low = values.iter().enumerate().filter_map(|(k, v)| match v {
        Value::Low(v) => {
            let (x, width) = across(k, k);
            Some(Hatch {
                x,
                width,
                y: Px(y(*v)),
                height: Px(FLOOR - y(*v)),
                title: has_words.then(|| format!("{} · {} · {LOW}", plot.x.key(k), number(*v))),
            })
        }
        _ => None,
    });
    let last = values.last().filter(|_| values.len() == n);
    let last = last.and_then(|value| {
        let is_part = value.of_part().is_some();
        let v = value.point().or(value.number().filter(|_| is_part))?;
        Some((Px(x(index(n - 1))), Px(y(v)), is_part))
    });
    Spark {
        id: frame.id,
        row,
        what: frame.what,
        name,
        paths,
        hatches: empty.collect(),
        lows: low.collect(),
        last,
    }
}
