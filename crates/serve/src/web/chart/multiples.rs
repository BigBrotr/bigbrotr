//! Small multiples: one small column chart for each series on one x axis, each with a scale of its own.

use askama::Template;

use super::columns::bars;
use super::draw::{Drawing, Mark, Px, Scale};
use super::{
    Column, Frame, LOW, Plot, Series, Value, draw_gaps, figure, hatches, key, named, nothing,
    number, numbers,
};
use crate::web::html::Html;

/// A column is this part of its period: more than in a chart that has the page for itself.
const BAR: f64 = 0.72;
const HEIGHT: f64 = 48.0;
/// The smallest box of a small chart: the least column of the grid of the stylesheet.
const SMALLEST: f64 = 200.0;

/// One small chart for each series, with its last and its largest value in words. A stack would show the trend of its
/// lowest part only.
pub fn multiples(frame: &Frame<'_>, plot: &Plot<'_>, series: &[Series<'_>]) -> Html {
    #[derive(Template)]
    #[template(path = "chart-multiples.html")]
    struct Multiples<'a> {
        unit: &'a str,
        charts: Vec<Multiple<'a>>,
        /// The first and the last period of every chart.
        ends: (String, String),
    }
    struct Multiple<'a> {
        name: &'a str,
        last: String,
        svg: Html,
        /// The largest value and its period.
        largest: Option<(String, String)>,
    }
    let (columns, n) = named(series);
    if n == 0 {
        return nothing(frame);
    }
    let drawings: Vec<Drawing> = columns.iter().map(|c| draw(plot, c, n)).collect();
    let charts = columns.iter().zip(&drawings).enumerate();
    let charts = charts.map(|(i, ((name, values), drawing))| {
        let known = values.iter().enumerate();
        let known = known.filter_map(|(k, v)| v.number().map(|v| (k, v)));
        // the first one of equal values
        let largest = known.reduce(|most, next| if next.1 > most.1 { next } else { most });
        Multiple {
            name,
            last: values.last().map(said).unwrap_or_default(),
            svg: drawing.svg(
                frame,
                &format!("{}-{i}", frame.id),
                &format!("{}: {name}", frame.what),
            ),
            largest: largest.map(|(k, most)| (number(most), plot.x.key(k))),
        }
    });
    let body = Html::of(&Multiples {
        unit: plot.unit,
        charts: charts.collect(),
        ends: (plot.x.key(0), plot.x.key(n - 1)),
    });
    let numbers = numbers(frame, plot, n, &columns);
    figure(frame, key(frame, hatches(&drawings)), body, numbers)
}

/// The last value in words, or why there is none.
fn said(value: &Value) -> String {
    match value {
        Value::Whole(v) => number(*v),
        Value::Part(v, _) => format!("{} so far", number(*v)),
        Value::Low(v) => format!("{}, {LOW}", number(*v)),
        Value::None(words) => (*words).to_owned(),
    }
}

fn draw(plot: &Plot<'_>, column: &Column, n: usize) -> Drawing {
    let (_, values) = column;
    let most = values.iter().filter_map(Value::number).fold(0.0, f64::max);
    let scale = Scale::to(most, 2.0, HEIGHT - 2.0);
    let mut drawing = Drawing::bare("ch-mult", SMALLEST, HEIGHT + 1.0);
    let column = std::slice::from_ref(column);
    draw_gaps(&mut drawing, plot, column, n, (2.0, HEIGHT - 2.0));
    bars(&mut drawing, plot, &scale, values, BAR);
    drawing.marks.push(Mark::Horizontal {
        y: Px(HEIGHT + 0.5),
        class: "axis",
    });
    drawing
}
