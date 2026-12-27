//! Small multiples: one small column chart for each series on one x axis, each with a scale of its own.

use askama::Template;

use super::columns::{bars, lit};
use super::draw::{Drawing, Mark, Px, Scale};
use super::hit::{draw_hits, have_targets};
use super::{
    Chart, Column, Frame, LOW, Plot, Series, Value, draw_gaps, figure, hatches, key, named,
    nothing, number, numbers,
};
use crate::web::html::Html;

/// A column is this part of its period: more than in a chart that has the page for itself.
const BAR: f64 = 0.72;
const HEIGHT: f64 = 48.0;
/// The smallest box of a small chart: the least column of the grid of the stylesheet.
const SMALLEST: f64 = 200.0;

/// One small chart for each series, with its last and its largest value in words. A stack would show the trend of its
/// lowest part only.
pub fn multiples(frame: &Frame<'_>, plot: &Plot<'_>, series: &[Series<'_>]) -> Chart {
    #[derive(Template)]
    #[template(path = "chart-multiples.html")]
    struct Multiples<'a> {
        unit: &'a str,
        charts: Vec<Multiple<'a>>,
        /// The first and the last period of every chart.
        ends: (String, String),
        /// What the one axis of all of them is.
        below: Html,
    }
    struct Multiple<'a> {
        name: &'a str,
        last: Html,
        svg: Html,
        /// The largest value and its period.
        largest: Option<(Html, String)>,
    }
    let (columns, n) = named(series);
    if n == 0 {
        return nothing(frame);
    }
    let drawings: Vec<Drawing> = columns
        .iter()
        .map(|c| draw(plot, c, n, have_targets(columns.len(), n)))
        .collect();
    let charts = columns.iter().zip(&drawings).enumerate();
    let charts = charts.map(|(i, ((name, values), drawing))| {
        let newest = values.last().filter(|_| plot.x.has_newest());
        let known = values.iter().enumerate();
        let known = known.filter_map(|(k, value)| Some((k, value, value.number()?)));
        // the first one of equal values
        let largest = known.reduce(|most, next| if next.2 > most.2 { next } else { most });
        Multiple {
            name,
            last: newest.map(said).unwrap_or_default(),
            svg: drawing.svg(
                frame,
                &format!("{}-{i}", frame.id),
                &format!("{}: {name}", frame.what),
            ),
            largest: largest.map(|(k, most, _)| (said(most), plot.x.short(k))),
        }
    });
    let body = Html::of(&Multiples {
        unit: plot.unit,
        charts: charts.collect(),
        ends: (plot.x.short(0), plot.x.short(n - 1)),
        below: plot.x.words(plot.period),
    });
    let numbers = numbers(frame, plot, n, &columns);
    figure(key(frame, hatches(&drawings)), body, numbers)
}

/// One small chart with the first and the last of its periods under it, for a place where its name and its last value
/// stand already: a headline number. Its values are under the pointer and in the numbers.
pub fn small(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]) -> Chart {
    #[derive(Template)]
    #[template(
        source = r#"{{ svg }}<p class="mult-x"><span>{{ first }}</span><span>{{ last }}</span></p>"#,
        ext = "html"
    )]
    struct Small {
        svg: Html,
        first: String,
        last: String,
    }
    let series = Series {
        name: frame.what,
        values: values.to_vec(),
    };
    let (columns, n) = named(&[series]);
    let Some(column) = columns.first().filter(|_| n > 0) else {
        return nothing(frame);
    };
    let drawing = draw(plot, column, n, true);
    let body = Html::of(&Small {
        svg: drawing.svg(frame, frame.id, frame.what),
        first: plot.x.short(0),
        last: plot.x.short(n - 1),
    });
    let numbers = numbers(frame, plot, n, &columns);
    figure(key(frame, hatches([&drawing])), body, numbers)
}

/// A value with the words that it never stands without, or why there is none.
fn said(value: &Value) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(number) = number %}<span class="d">{{ number }}</span>{% endif %}{{ words }}"#,
        ext = "html"
    )]
    struct Said {
        number: Option<String>,
        words: String,
    }
    Html::of(&Said {
        number: value.number().map(number),
        words: match value {
            Value::Whole(_) => String::new(),
            Value::Part(..) => format!(" {}", value.of_part().unwrap_or_default()),
            Value::Low(_) => format!(", {LOW}"),
            Value::None(words) => (*words).to_owned(),
        },
    })
}

fn draw(plot: &Plot<'_>, column: &Column, n: usize, is_pointed: bool) -> Drawing {
    let (_, values) = column;
    let most = values.iter().filter_map(Value::number).fold(0.0, f64::max);
    let scale = Scale::to(most, 2.0, HEIGHT - 2.0);
    let mut drawing = Drawing::bare("ch-mult", SMALLEST, HEIGHT + 1.0);
    let column = std::slice::from_ref(column);
    draw_gaps(&mut drawing, column, n, (2.0, HEIGHT - 2.0));
    bars(&mut drawing, &scale, values, BAR);
    drawing.marks.push(Mark::Horizontal {
        y: Px(HEIGHT + 0.5),
        class: "axis",
    });
    let lit = lit(&scale, values, BAR);
    if is_pointed {
        draw_hits(&mut drawing, plot, (column, n), (2.0, HEIGHT), lit);
    }
    drawing
}
