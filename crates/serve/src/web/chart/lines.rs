//! Lines over time: the values of a period stand at its middle, a line joins two neighbours and never crosses a gap. The
//! months of low coverage are a hatched band under the lines, which go on over it.

use super::axis::{centre, index};
use super::draw::{
    Across, Anchor, Drawing, FIELD, Hatch, Mark, Part, Path, Pc, Px, Scale, Text, cut, spread,
    width,
};
use super::hit::draw_hits;
use super::stacked::PARTS;
use super::{
    Chart, Column, Frame, Plot, Series, Value, alone, low_runs, named, nothing, number, numbers,
    plotted, say_gaps, silent,
};

/// Lines from 0, each with its last, its largest and its smallest value beside it: at most four in one drawing
/// (docs/spec/web.md#charts), which the key names. A value of a part of its period is a ring that no line reaches: the step
/// to it would be mostly of the time that is not over.
pub fn series(frame: &Frame<'_>, plot: &Plot<'_>, lines: &[Series<'_>]) -> Chart {
    let (lines, n) = named(lines);
    if n == 0 {
        return nothing(frame);
    }
    let columns: Vec<Column> = match lines.as_slice() {
        [(_, values)] => vec![(plot.unit.to_owned(), values.clone())],
        many => many
            .iter()
            .map(|(name, values)| (format!("{name}, {}", plot.unit), values.clone()))
            .collect(),
    };
    let numbers = numbers(frame, plot, n, &columns);
    if let Some(alone) = alone(frame, plot, &lines, &numbers) {
        return alone;
    }
    let forms = [false, true].map(|narrow| draw(plot, &lines, n, narrow, 0.0));
    let key = match lines.as_slice() {
        [_] => Vec::new(),
        many => {
            let of = PARTS.iter().zip(many);
            of.map(|((_, form), (name, _))| (*form, name.clone()))
                .collect()
        }
    };
    plotted(frame, plot, key, forms, numbers)
}

/// A value of a line at its place.
#[derive(Clone, Copy)]
struct Point {
    k: usize,
    v: f64,
}

/// `room`: the least room at the right of the plot, for the labels of a drawing on the same axis over this one.
pub(super) fn draw(
    plot: &Plot<'_>,
    lines: &[Column],
    n: usize,
    narrow: bool,
    room: f64,
) -> Drawing {
    const TOP: f64 = 24.0;
    let many = lines.len() > 1;
    let values = lines.iter().flat_map(|(_, values)| values);
    let (steps, height) = if narrow { (2.0, 130.0) } else { (5.0, 150.0) };
    let values = values.filter_map(Value::number);
    let scale = Scale::over(plot.unit, values, steps, (TOP, height));
    let points = points(lines);
    // the last value of each line, the words of one in part, and its label
    let ends: Vec<(usize, Point, Option<&str>, Vec<Part>)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, (name, values))| {
            let mut values = values.iter().enumerate().rev();
            let (last, words) = values.find_map(|(k, value)| {
                let words = value.of_part();
                let v = value
                    .point()
                    .or_else(|| value.number().filter(|_| words.is_some()))?;
                Some((Point { k, v }, words))
            })?;
            let label = end_label(plot, name, (last, words), n, many, narrow);
            Some((i, last, words, label))
        })
        .collect();
    let widest = ends
        .iter()
        .map(|(.., label)| width(label))
        .fold(0.0, f64::max);
    let right = match (narrow, many) {
        (false, false) => (widest + 12.0).max(104.0),
        (false, true) => (widest + 12.0).max(124.0),
        (true, true) => (widest + 10.0).max(64.0),
        (true, false) => 0.0,
    };
    let left = scale.room().max(if narrow { 44.0 } else { 52.0 });
    let class = if narrow { "ch-series n" } else { "ch-series" };
    let mut drawing = Drawing::new(narrow, class, left, right.max(room));
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    say_gaps(&mut drawing, lines, n, (TOP, scale.height));
    trace(&mut drawing, &scale, lines, n, |i| colour(i, many));

    let places: Vec<f64> = ends.iter().map(|(_, last, ..)| scale.y(last.v)).collect();
    let places = spread(&places, 16.0, TOP, scale.floor() + 6.0);
    for ((i, last, words, label), place) in ends.iter().zip(places) {
        let (x, y) = (Pc(centre(last.k, n)), scale.y(last.v));
        drawing.marks.push(Mark::Dot {
            x,
            y: Px(y),
            radius: Px(3.5),
            class: colour(*i, many),
            is_ring: words.is_some(),
        });
        if many && !narrow && last.k + 1 < n {
            // from the point to its label
            let from = centre(last.k, n);
            drawing.marks.push(Mark::Rect {
                x: Across::Share(Pc(from), Pc(1.0 - from)),
                y: Px(y - 0.5),
                height: Px(1.0),
                class: "lead-r",
            });
        }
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
        let said = ends.iter().find(|(of, ..)| *of == i);
        let said = said.map(|(_, last, ..)| last.v);
        extremes(&mut drawing, &scale, &points, (i, said), n);
    }
    if many && narrow {
        // beside the plot there is room for the numbers alone
        for (i, (name, _)) in lines.iter().enumerate() {
            name_beside(&mut drawing, &scale, &points, (i, name), n);
        }
    }
    plot.x.draw(&mut drawing, n, scale.floor());
    // a rule at the period: the pointer may be far from every line
    let rule = |k: usize| {
        silent(lines, k).is_none().then(|| {
            let x = Across::Pixels(Pc(centre(k, n)), Px(1.0), Anchor::Middle);
            (x, TOP, scale.height)
        })
    };
    draw_hits(&mut drawing, plot, (lines, n), (TOP, scale.floor()), rule);
    drawing
}

/// The points of each line.
fn points(lines: &[Column]) -> Vec<Vec<Point>> {
    let of = |(_, values): &Column| {
        let points = values.iter().enumerate();
        points
            .filter_map(|(k, v)| v.point().map(|v| Point { k, v }))
            .collect()
    };
    lines.iter().map(of).collect()
}

/// The lines in the field of `scale`, each in its colour, over the bands of low coverage. One line has its area under it.
fn trace(
    drawing: &mut Drawing,
    scale: &Scale,
    lines: &[Column],
    n: usize,
    colour: impl Fn(usize) -> String,
) {
    let (top, height) = (scale.floor() - scale.height, scale.height);
    let bands = low_runs(lines, n);
    let bands = bands.into_iter().map(|(first, last, _)| Hatch {
        x: Across::Share(
            Pc(index(first) / index(n)),
            Pc(index(last + 1 - first) / index(n)),
        ),
        y: Px(top),
        height: Px(height),
        title: String::new(),
    });
    let bands: Vec<Hatch> = bands.collect();
    if !bands.is_empty() {
        drawing.has_low = true;
        drawing.marks.push(Mark::Hatches("hatchbox lowband", bands));
    }
    let mut paths = Vec::new();
    // the first one is over the others
    for (i, points) in points(lines).iter().enumerate().rev() {
        let class = colour(i);
        let runs = points.chunk_by(|a, b| a.k + 1 == b.k);
        let (alone, joined): (Vec<&[Point]>, Vec<&[Point]>) = runs.partition(|run| run.len() == 1);
        let path = |runs, area| path(runs, n, scale.top, area);
        if lines.len() == 1 {
            paths.push(Path::line(format!("area {class}"), path(&joined, true)));
        }
        paths.push(Path::line(format!("line {class}"), path(&joined, false)));
        paths.push(Path::line(
            format!("line alone {class}"),
            path(&alone, false),
        ));
    }
    drawing.push_paths((top, height), paths);
}

/// The line of a small chart whose columns would be too thin, over the line of the other period, which has the colour of its
/// marks; a last value of a part of its period is a ring.
pub(super) fn small(drawing: &mut Drawing, scale: &Scale, own: &Column, then: Option<&Column>) {
    let (_, values) = own;
    let n = values.len();
    let lines: Vec<Column> = [own].into_iter().chain(then).cloned().collect();
    let colour = |i| if i == 0 { "c-ink" } else { "cp-2" }.to_owned();
    trace(drawing, scale, &lines, n, colour);
    let last = values.iter().enumerate().rev();
    let mut last = last.filter_map(|(k, value)| Some((k, value.number()?, value.of_part())));
    if let Some((k, v, Some(_))) = last.next() {
        drawing.marks.push(Mark::Dot {
            x: Pc(centre(k, n)),
            y: Px(scale.y(v)),
            radius: Px(2.5),
            class: "c-ink".to_owned(),
            is_ring: true,
        });
    }
}

/// The name of line `i` over or under it, at the point nearest to its middle where it covers no line and no words; with no
/// such place the key alone has it.
fn name_beside(
    drawing: &mut Drawing,
    scale: &Scale,
    lines: &[Vec<Point>],
    (i, name): (usize, &str),
    n: usize,
) {
    let Some(own) = lines.get(i) else { return };
    let label = vec![("meth", cut(name, 20))];
    let plot = drawing.plot();
    let half = width(&label) / 2.0;
    let at = |p: &Point| (centre(p.k, n) * plot, scale.y(p.v));
    // from the top of the letters to under them, 2 px free
    let is_in = |y: f64, from: f64, to: f64| from.min(to) < y + 5.0 && from.max(to) > y - 13.0;
    let covers = |x: f64, y: f64| {
        let meets = |a: (f64, f64), b: (f64, f64)| {
            let (from, to) = (a.0.max(x - half), b.0.min(x + half));
            let on = |x: f64| a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0).max(1.0);
            from <= to && is_in(y, on(from), on(to))
        };
        lines.iter().any(|line| {
            let next = line.iter().skip(1).chain(line.last());
            line.iter().zip(next).any(|(a, b)| meets(at(a), at(b)))
        })
    };
    let mut places: Vec<&Point> = own.iter().collect();
    places.sort_by_key(|p| (2 * p.k).abs_diff(n));
    for point in places {
        let (x, y) = at(point);
        for y in [y - 9.0, y + 18.0, y - 15.0, y + 24.0] {
            let text = Text {
                x: Pc(centre(point.k, n)),
                dx: Px(0.0),
                y: Px(y),
                anchor: Anchor::Middle,
                class: "halo",
                parts: label.clone(),
            };
            if y < scale.floor() - 2.0 && !covers(x, y) && drawing.write_if_free(text) {
                return;
            }
        }
    }
}

/// The colour of a line: ink for one, else the data colours of the design system in their order. The label of the line
/// says the same.
pub(super) fn colour(i: usize, many: bool) -> String {
    match i {
        _ if !many => "c-ink".to_owned(),
        0..=3 => format!("cp-{}", i + 1),
        _ => "c-other".to_owned(),
    }
}

/// The last value of a line, with the words of one in part, after its name where there are more and room for it, and with
/// its period when a gap follows it. The number stays whole. A name is cut to the room that the number leaves, to three
/// characters at least: the key has it whole; and the unit, which stands over the drawing too, goes before a name is cut.
fn end_label(
    plot: &Plot<'_>,
    name: &str,
    (last, words): (Point, Option<&str>),
    n: usize,
    many: bool,
    narrow: bool,
) -> Vec<Part> {
    let beside = many && narrow;
    let label = |longest: usize, unit: bool| {
        let mut parts = Vec::new();
        if many && !narrow {
            parts.push(("meth", format!("{} ", cut(name, longest))));
        }
        parts.push(("val", number(last.v)));
        if unit && !beside {
            parts.push(("u", format!(" {}", plot.unit_of(last.v))));
        }
        parts.extend(words.map(|words| ("word", format!(" {words}"))));
        if last.k + 1 < n && !beside {
            parts.push(("word", plot.x.joint().to_owned()));
            parts.push(("val", plot.x.short(last.k)));
        }
        parts
    };
    let (room, longest) = if beside { (150.0, 3) } else { (228.0, 16) };
    (3..=longest)
        .rev()
        .flat_map(|longest| [label(longest, true), label(longest, false)])
        .find(|label| width(label) <= room)
        .unwrap_or_else(|| label(3, false))
}

/// The path of a line: one piece for each run of neighbours. `area`: closed along the axis. A run of one point goes to
/// itself, which the round cap of the stylesheet draws as a dot.
fn path(runs: &[&[Point]], n: usize, top: f64, area: bool) -> String {
    let piece = |run: &&[Point]| {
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
    let pieces: Vec<String> = runs.iter().map(piece).collect();
    pieces.join(" ")
}

/// The largest and the smallest value of line `i`, where they find room away from the other lines: the numbers hold
/// every value. `said`: the one that stands beside it already.
fn extremes(
    drawing: &mut Drawing,
    scale: &Scale,
    lines: &[Vec<Point>],
    (i, said): (usize, Option<f64>),
    n: usize,
) {
    let Some(points) = lines.get(i) else { return };
    let by_value = |a: &&Point, b: &&Point| a.v.total_cmp(&b.v);
    let largest = points.iter().max_by(by_value);
    // of equal values one label
    let smallest = points.iter().min_by(by_value);
    let smallest = smallest.filter(|s| largest.is_some_and(|l| l.v > s.v));
    // the baseline over the point, and under it
    for (point, first, second) in [(largest, -9.0, 18.0), (smallest, 18.0, -9.0)] {
        let Some(point) = point.filter(|p| Some(p.v) != said) else {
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
