//! Sparklines, the small series of the pages: a line of 112 by 22 px from 0, beside a value in a tile or a table cell.

use askama::Template;

use super::axis::index;
use super::draw::{HATCH_MIN, Px, trimmed};
use super::hit::have_targets;
use super::{Column, Frame, Plot, Series, Value, low_runs, named, numbers, run};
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
    /// The runs of low coverage, over the whole height under the line. A period with no value is an empty place.
    bands: Vec<Band>,
    /// The last value, where it is the last period; true for one of a part of it, which no line reaches.
    last: Option<(Px, Px, bool)>,
}

struct Band {
    x: Px,
    width: Px,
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
        .map(|(row, column)| {
            // a line with no point would read as zero: the row says why it has none
            let has_number = column.1.iter().any(|value| value.number().is_some());
            let line = has_number.then(|| spark(frame, plot, row, column, (n, has_words)));
            line.map_or_else(Html::default, |line| Html::of(&line))
        })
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
    let bands = low_runs(std::slice::from_ref(column), n).into_iter();
    let bands = bands.map(|(first, last, words)| {
        let from = match first {
            0 => 0.0,
            k => x(index(k) - 0.5).round(),
        };
        let to = match last + 1 {
            end if end == n => WIDTH,
            end => x(index(end) - 0.5).round(),
        };
        Band {
            x: Px(from),
            width: Px((to - from).max(HATCH_MIN)),
            title: has_words.then(|| format!("{words} · {}", run(plot, first, last))),
        }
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
        bands: bands.collect(),
        last,
    }
}
