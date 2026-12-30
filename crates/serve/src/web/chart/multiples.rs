//! Small multiples: one small chart for each series on one x axis, each with a scale of its own. Its columns are a line
//! where they would be too thin.

use askama::Template;

use super::axis::{centre, index};
use super::columns::{bars, lit, marks_of_then, numbers_of};
use super::draw::{Across, Anchor, Drawing, Mark, Pc, Px, Scale, Text};
use super::hit::{LEAST, draw_hits, have_targets};
use super::lines;
use super::{
    Chart, Column, Frame, LOW, Plot, Series, THEN, Then, Value, alone, empty, figure, key, low,
    named, nothing, number, numbers, reasons, say_gaps,
};
use crate::web::fmt;
use crate::web::html::Html;

/// A column is this part of its period: more than in a chart that has the page for itself.
const BAR: f64 = 0.72;
const HEIGHT: f64 = 48.0;
/// The smallest box of a small chart: the least column of the grid of the stylesheet.
const SMALLEST: f64 = 200.0;
/// The narrowest period with a column: under a pointer it is as narrow.
const COLUMN: f64 = LEAST;

/// One small chart for each series, with its last and its largest value in words. A stack would show the trend of its
/// lowest part only.
pub fn multiples(frame: &Frame<'_>, plot: &Plot<'_>, series: &[Series<'_>]) -> Chart {
    multiples_against(frame, plot, series, None)
}

/// `multiples` with the numbers of another period.
pub fn multiples_against(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    series: &[Series<'_>],
    then: Option<&Then<'_>>,
) -> Chart {
    #[derive(Template)]
    #[template(path = "chart-multiples.html")]
    struct Multiples<'a> {
        unit: &'a str,
        charts: Vec<Multiple<'a>>,
        /// What the one axis of all of them is.
        below: Html,
        empty: Option<String>,
    }
    struct Multiple<'a> {
        name: &'a str,
        last: Html,
        svg: Html,
        /// The largest value and its period, over the chart: under it they would read as a date of the axis.
        largest: Option<(Html, String)>,
    }
    let (columns, n) = named(series);
    if n == 0 {
        return nothing(frame);
    }
    let numbers = numbers(frame, plot, n, &columns);
    if let Some(alone) = alone(frame, plot, &columns, &numbers) {
        return alone;
    }
    let drawings: Vec<Drawing> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let then = then.and_then(|then| then.column(i));
            draw(plot, (c, then.as_ref()), n, have_targets(columns.len(), n))
        })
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
            last: if largest.is_some() {
                newest.map(said).unwrap_or_default()
            } else {
                fmt::said(&reasons(values.iter()))
            },
            svg: drawing.svg(
                frame,
                &format!("{}-{i}", frame.id),
                &format!("{}: {name}", frame.what),
            ),
            largest: largest.map(|(k, most, _)| (said(most), plot.x.short(k))),
        }
    });
    // a chart with no number at all says why beside its name
    let with_number = columns.iter().zip(&drawings);
    let with_number = with_number.filter(|((_, values), _)| has_number(values));
    let empty = empty(plot, with_number.map(|(_, drawing)| drawing));
    let body = Html::of(&Multiples {
        unit: plot.unit,
        charts: charts.collect(),
        below: plot.x.words(plot.period),
        empty,
    });
    let then = then.map(|then| (THEN, then.name.to_owned()));
    let key = key(frame, then.into_iter().chain(low(&drawings)).collect());
    figure(key, body, numbers)
}

/// One small chart, for a place where its name and its last value
/// stand already: a headline number. Its values are under the pointer and in the numbers. With one value or none there is
/// nothing to draw: the headline has it.
pub fn small(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]) -> Chart {
    #[derive(Template)]
    #[template(
        source = r#"{{ svg }}{% if let Some(words) = empty %}<p class="chart-x">{{ words }}</p>{% endif %}"#,
        ext = "html"
    )]
    struct Small {
        svg: Html,
        empty: Option<String>,
    }
    let series = Series {
        name: frame.what,
        values: values.to_vec(),
    };
    let (columns, n) = named(&[series]);
    let Some(column) = columns.first().filter(|_| n > 0) else {
        return nothing(frame);
    };
    let numbers = numbers(frame, plot, n, &columns);
    if alone(frame, plot, &columns, &numbers).is_some() {
        return Chart {
            numbers,
            ..Chart::default()
        };
    }
    let drawing = draw(plot, (column, None), n, true);
    let body = Html::of(&Small {
        svg: drawing.svg(frame, frame.id, frame.what),
        empty: empty(plot, [&drawing]),
    });
    let key = key(frame, low([&drawing]).into_iter().collect());
    figure(key, body, numbers)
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

fn has_number(values: &[Value]) -> bool {
    values.iter().any(|value| value.number().is_some())
}

/// The columns, or a line, with the first and the last period under them.
fn draw(
    plot: &Plot<'_>,
    (column, then): (&Column, Option<&Column>),
    n: usize,
    is_pointed: bool,
) -> Drawing {
    let (_, values) = column;
    let known = values.iter().filter_map(Value::number);
    let most = known.chain(numbers_of(then)).fold(0.0, f64::max);
    let scale = Scale::to(most, 2.0, HEIGHT - 2.0);
    let mut drawing = Drawing::bare("ch-mult", SMALLEST, HEIGHT + 20.0);
    let is_line = COLUMN * index(n) > SMALLEST;
    if !is_line {
        drawing.keep_to_columns(n, BAR);
    }
    let one = std::slice::from_ref(column);
    if has_number(values) {
        say_gaps(&mut drawing, one, n, (2.0, HEIGHT - 2.0));
    }
    if is_line {
        lines::small(&mut drawing, &scale, column, then);
    } else {
        bars(&mut drawing, &scale, values, BAR);
        if let Some((_, then)) = then {
            marks_of_then(&mut drawing, &scale, then, BAR);
        }
    }
    drawing.marks.push(Mark::Horizontal {
        y: Px(HEIGHT + 0.5),
        class: "axis",
    });
    for (k, at, anchor) in [(0, 0.0, Anchor::Start), (n - 1, 1.0, Anchor::End)] {
        drawing.write_if_free(Text {
            x: Pc(at),
            dx: Px(0.0),
            y: Px(HEIGHT + 15.0),
            anchor,
            class: "word",
            parts: vec![("", plot.x.short(k))],
        });
    }
    if is_pointed {
        let column = lit(&scale, values, BAR);
        // on a line a rule at the period, as in a large chart
        let rule = |k| Across::Pixels(Pc(centre(k, n)), Px(1.0), Anchor::Middle);
        let lit = |k| match column(k)? {
            _ if is_line => Some((rule(k), 2.0, HEIGHT - 2.0)),
            column => Some(column),
        };
        let columns: Vec<Column> = one.iter().chain(then).cloned().collect();
        draw_hits(&mut drawing, plot, (&columns, n), (2.0, HEIGHT), lit);
    }
    drawing
}
