//! Lines over time: the values of a period stand at its middle, a line joins two neighbours and never crosses a gap.

use super::axis::{centre, index};
use super::draw::{Across, Anchor, Drawing, FIELD, Mark, Part, Pc, Px, Scale, Text, spread, width};
use super::{Frame, Plot, Value, figure, gaps, nothing, number, numbers, shown, silent};
use crate::web::fmt;
use crate::web::html::Html;

/// One line of a chart: at most four in one drawing (docs/spec/web.md#charts).
#[derive(Clone, Debug)]
pub struct Line<'a> {
    /// Beside its last value, where there is more than one line.
    pub name: &'a str,
    pub values: Vec<Value>,
}

/// Lines from 0, each with its last, its largest and its smallest value beside it.
pub fn series(frame: &Frame<'_>, plot: &Plot<'_>, lines: &[Line<'_>]) -> Html {
    let n = lines
        .iter()
        .map(|line| line.values.len())
        .max()
        .unwrap_or(0);
    if n == 0 {
        return nothing(frame);
    }
    let lines: Vec<(String, Vec<Value>)> = lines
        .iter()
        .map(|line| (fmt::visible(line.name), shown(&line.values, n)))
        .collect();
    let forms = [false, true].map(|narrow| draw(plot, &lines, n, narrow));
    let columns: Vec<(String, Vec<Value>)> = match lines.as_slice() {
        [(_, values)] => vec![(plot.unit.to_owned(), values.clone())],
        many => many
            .iter()
            .map(|(name, values)| (format!("{name}, {}", plot.unit), values.clone()))
            .collect(),
    };
    figure(frame, plot, n, forms, numbers(frame, plot, n, &columns))
}

/// A value of a line at its place.
#[derive(Clone, Copy)]
struct Point {
    k: usize,
    v: f64,
}

fn draw(plot: &Plot<'_>, lines: &[(String, Vec<Value>)], n: usize, narrow: bool) -> Drawing {
    const TOP: f64 = 24.0;
    let many = lines.len() > 1;
    let numbers = || {
        lines
            .iter()
            .flat_map(|(_, values)| values)
            .filter_map(Value::number)
    };
    let scale = Scale::over(
        numbers().fold(0.0, f64::max),
        numbers().all(|v| v.fract() == 0.0),
        if narrow { 2.0 } else { 5.0 },
        TOP,
        if narrow { 130.0 } else { 150.0 },
    );
    let points: Vec<Vec<Point>> = lines
        .iter()
        .map(|(_, values)| {
            let points = values.iter().enumerate();
            points
                .filter_map(|(k, v)| v.point().map(|v| Point { k, v }))
                .collect()
        })
        .collect();
    // the last point of each line, and its label
    let ends: Vec<(usize, Point, Vec<Part>)> = lines
        .iter()
        .zip(&points)
        .enumerate()
        .filter_map(|(i, ((name, _), points))| {
            let last = *points.last()?;
            Some((i, last, end_label(plot, name, last, n, many, narrow)))
        })
        .collect();
    let widest = ends
        .iter()
        .map(|(_, _, label)| width(label))
        .fold(0.0, f64::max);
    let right = match (narrow, many) {
        (false, false) => (widest + 12.0).max(104.0),
        (false, true) => (widest + 12.0).max(124.0),
        (true, true) => (widest + 10.0).max(64.0),
        (true, false) => 0.0,
    };
    let left = scale.room().max(if narrow { 44.0 } else { 52.0 });
    let class = if narrow { "ch-series n" } else { "ch-series" };
    let mut drawing = Drawing::new(narrow, class, left, right);
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    for (first, last, words) in gaps(n, |k| silent(lines, k)) {
        let title = format!("{words} · {} to {}", plot.x.key(first), plot.x.key(last));
        let span = (index(first) / index(n), index(last + 1) / index(n));
        drawing.gap(span, TOP, scale.height, words, title);
    }
    for (name, values) in lines {
        for (k, value) in values.iter().enumerate() {
            if let Value::Low(v) = value {
                let name = if many {
                    format!("{name} · ")
                } else {
                    String::new()
                };
                let title = format!(
                    "{name}{} · {} {} · {}",
                    plot.x.key(k),
                    number(*v),
                    plot.unit,
                    super::LOW
                );
                drawing.low(
                    Across::Share(Pc(index(k) / index(n)), Pc(1.0 / index(n))),
                    &scale,
                    *v,
                    title,
                );
            }
        }
    }
    let mut paths = Vec::new();
    for (i, points) in points.iter().enumerate() {
        let class = colour(i, many);
        if !many {
            paths.push((format!("area {class}"), path(points, n, scale.top, true)));
        }
        paths.push((format!("line {class}"), path(points, n, scale.top, false)));
    }
    paths.retain(|(_, d)| !d.is_empty());
    drawing.marks.push(Mark::Lines {
        y: Px(TOP),
        height: Px(scale.height),
        paths,
    });

    let places: Vec<f64> = ends.iter().map(|(_, last, _)| scale.y(last.v)).collect();
    let places = spread(&places, 16.0, TOP, scale.floor() + 6.0);
    for ((i, last, label), place) in ends.iter().zip(places) {
        let (x, y) = (Pc(centre(last.k, n)), scale.y(last.v));
        let name = lines.get(*i).map_or("", |(name, _)| name);
        let title = format!(
            "{name} · {} {} · {}",
            number(last.v),
            plot.unit,
            plot.x.key(last.k)
        );
        drawing.marks.push(Mark::Dot {
            x,
            y: Px(y),
            class: colour(*i, many),
            title,
        });
        if many || !narrow {
            drawing.write(Text {
                x: Pc(1.0),
                dx: Px(if narrow { 8.0 } else { 10.0 }),
                y: Px(place + 4.0),
                anchor: Anchor::Start,
                class: "",
                parts: label.clone(),
            });
        } else if !drawing.beside(x, y - 9.0, "halo", label)
            && !drawing.beside(x, y + 18.0, "halo", label)
        {
            drawing.write(Text {
                x: Pc(1.0),
                dx: Px(0.0),
                y: Px(y - 9.0),
                anchor: Anchor::End,
                class: "halo",
                parts: label.clone(),
            });
        }
    }
    for i in 0..points.len() {
        extremes(&mut drawing, &scale, &points, i, n);
    }
    plot.x.draw(&mut drawing, n, scale.floor());
    drawing
}

/// The colour of a line: ink for one, else the data colours of the design system in their order. The label of the line
/// says the same.
fn colour(i: usize, many: bool) -> String {
    match i {
        _ if !many => "c-ink".to_owned(),
        0..=3 => format!("cp-{}", i + 1),
        _ => "c-other".to_owned(),
    }
}

/// The last value of a line, after its name where there are more, and with its period when a gap follows it. The number
/// stays whole. A name is cut to the room that the number leaves, to three characters at least, because the colour
/// alone names no line; and the unit, which stands over the drawing too, goes before a name is cut.
fn end_label(
    plot: &Plot<'_>,
    name: &str,
    last: Point,
    n: usize,
    many: bool,
    narrow: bool,
) -> Vec<Part> {
    let beside = many && narrow;
    let label = |longest: usize, unit: bool| {
        let mut parts = Vec::new();
        if many {
            let mut name = name.to_owned();
            if name.chars().count() > longest {
                name = name.chars().take(longest - 1).chain(['…']).collect();
            }
            parts.push(("meth", format!("{name} ")));
        }
        parts.push(("val", number(last.v)));
        if unit && !beside {
            parts.push(("u", format!(" {}", plot.unit)));
        }
        if last.k + 1 < n && !beside {
            parts.push(("word", " on ".to_owned()));
            parts.push(("val", plot.x.short(last.k)));
        }
        parts
    };
    let (room, longest) = if beside { (86.0, 8) } else { (228.0, 16) };
    (3..=longest)
        .rev()
        .flat_map(|longest| [label(longest, true), label(longest, false)])
        .find(|label| width(label) <= room)
        .unwrap_or_else(|| label(3, false))
}

/// The path of a line: one piece for each run of neighbours. `area`: closed along the axis. A run of one point goes to
/// itself, which the round cap of the stylesheet draws as a dot.
fn path(points: &[Point], n: usize, top: f64, area: bool) -> String {
    let piece = |run: &[Point]| {
        let mut places: Vec<(f64, f64)> = run
            .iter()
            .map(|p| (centre(p.k, n) * FIELD, FIELD - p.v / top * FIELD))
            .collect();
        let ends = places.first().copied().zip(places.last().copied());
        if let Some((first, last)) = ends {
            if area {
                places.insert(0, (first.0, FIELD));
                places.push((last.0, FIELD));
            } else if run.len() == 1 {
                places.push(last);
            }
        }
        let places: Vec<String> = places
            .into_iter()
            .map(|(x, y)| format!("{} {}", Px(x), Px(y)))
            .collect();
        format!("M{}{}", places.join(" L"), if area { "Z" } else { "" })
    };
    let pieces: Vec<String> = points.chunk_by(|a, b| a.k + 1 == b.k).map(piece).collect();
    pieces.join(" ")
}

/// The largest and the smallest value of line `i`, where they find room away from the other lines: the numbers hold
/// every value.
fn extremes(drawing: &mut Drawing, scale: &Scale, lines: &[Vec<Point>], i: usize, n: usize) {
    let Some(points) = lines.get(i) else { return };
    let by_value = |a: &&Point, b: &&Point| a.v.total_cmp(&b.v);
    let largest = points.iter().max_by(by_value);
    let smallest = points.iter().min_by(by_value);
    let last = points.last().map(|p| p.v);
    // the baseline over the point, and under it
    for (point, first, second) in [(largest, -9.0, 18.0), (smallest, 18.0, -9.0)] {
        let Some(point) = point.filter(|p| Some(p.v) != last) else {
            continue;
        };
        let at = scale.y(point.v);
        let clear = |y: &f64| {
            let mut others = lines.iter().enumerate().filter(|(other, _)| *other != i);
            *y < scale.floor() - 2.0
                && others.all(|(_, line)| {
                    let beside = line.iter().find(|p| p.k == point.k);
                    beside.is_none_or(|p| (scale.y(p.v) - (y - 4.0)).abs() >= 14.0)
                })
        };
        let label = [("val", number(point.v))];
        [at + first, at + second]
            .into_iter()
            .filter(clear)
            .any(|y| drawing.beside(Pc(centre(point.k, n)), y, "halo", &label));
    }
}
