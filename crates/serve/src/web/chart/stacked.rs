//! Stacked columns: the parts of a whole, period by period.

use super::axis::{centre, index};
use super::columns::{BAR, known, label_largest, label_last, label_marks, last, lit, slot, top};
use super::draw::{
    Anchor, Drawing, Form, HATCH, Mark, Part, Path, Pc, Px, Scale, Text, block, cut, portions,
    spread, width,
};
use super::hit::draw_hits;
use super::{
    Chart, Column, Frame, Plot, Series, Value, alone, named, nothing, number, numbers, plotted,
    say_gaps,
};

/// The class of each part, from the floor up, and its form in the key: the data colours in their order, as many as a
/// chart has parts at most (docs/spec/web.md#charts).
pub(super) const PARTS: [(&str, Form); 6] = [
    ("band cp-1", &[("band cp-1", 0.0, 14.0)]),
    ("band cp-2", &[("band cp-2", 0.0, 14.0)]),
    ("band cp-3", &[("band cp-3", 0.0, 14.0)]),
    ("band cp-4", &[("band cp-4", 0.0, 14.0)]),
    ("band cp-5", &[("band cp-5", 0.0, 14.0)]),
    ("band cp-6", &[("band cp-6", 0.0, 14.0)]),
];

/// What the parts of a stack are, which gives them their looks.
#[derive(Clone, Copy, Debug)]
pub enum Looks {
    /// Things side by side: the data colours in their order.
    Data,
    /// How the relays covered a month, in the looks that the bands of the same page have: covered, partly, refused, paused
    /// and not asked, the hatch.
    Coverage,
}

impl Looks {
    fn parts(self) -> &'static [(&'static str, Form)] {
        match self {
            Looks::Data => &PARTS,
            Looks::Coverage => &[
                ("cell-full", &[("cell-full", 0.0, 14.0)]),
                ("cell-halffill", &[("cell-halffill", 0.0, 14.0)]),
                ("cell-ring", &[("cell-ring", 0.75, 12.5)]),
                ("bar", &[("bar", 0.0, 14.0)]),
                ("hatchbox", HATCH),
            ],
        }
    }
}

/// Columns from 0, each made of its parts, which are all of the whole. More parts than a chart has colours are one last
/// part, "others". A period in which a part has no value has no whole, so it is a gap; a period with low coverage is
/// one hatch as high as its whole, and one that still runs has an outline and "so far".
pub fn stacked(frame: &Frame<'_>, plot: &Plot<'_>, parts: &[Series<'_>], looks: Looks) -> Chart {
    let (parts, n) = named(parts);
    if n == 0 {
        return nothing(frame);
    }
    let looks = looks.parts();
    let parts = folded(parts, n, looks.len());
    let all = ("All".to_owned(), wholes(&parts, n));
    let columns: Vec<Column> = parts.iter().chain([&all]).cloned().collect();
    let numbers = numbers(frame, plot, n, &columns);
    // of one part, the whole says the same a second time
    let said = columns.get(usize::from(parts.len() == 1)..);
    if let Some(alone) = alone(frame, plot, said.unwrap_or_default(), &numbers) {
        return alone;
    }
    let forms = [false, true].map(|narrow| draw(plot, &parts, looks, &all, n, narrow));
    let names = parts.iter().map(|(name, _)| name.clone());
    let key = looks
        .iter()
        .zip(names)
        .map(|((_, form), name)| (*form, name));
    plotted(frame, plot, key.collect(), forms, numbers)
}

/// The parts, with the last ones as one where there are more than a chart has colours.
fn folded(mut parts: Vec<Column>, n: usize, most: usize) -> Vec<Column> {
    if parts.len() > most {
        let others = parts.split_off(most - 1);
        parts.push((format!("{} others", others.len()), wholes(&others, n)));
    }
    parts
}

/// The sum of the parts of each period.
fn wholes(parts: &[Column], n: usize) -> Vec<Value> {
    let whole = |k: usize| {
        let mut sum = Value::Whole(0.0);
        for value in parts.iter().filter_map(|(_, values)| values.get(k)) {
            let add = |v: f64| v + value.number().unwrap_or(0.0);
            sum = match (sum, value) {
                (Value::None(words), _) | (_, &Value::None(words)) => Value::None(words),
                (Value::Low(v), _) | (Value::Whole(v) | Value::Part(v, _), Value::Low(_)) => {
                    Value::Low(add(v))
                }
                (Value::Part(v, words), _) => Value::Part(add(v), words),
                (Value::Whole(v), Value::Part(_, words)) => Value::Part(add(v), words.clone()),
                (Value::Whole(v), Value::Whole(_)) => Value::Whole(add(v)),
            };
        }
        sum
    };
    (0..n).map(whole).collect()
}

fn draw(
    plot: &Plot<'_>,
    parts: &[Column],
    looks: &[(&'static str, Form)],
    all: &Column,
    n: usize,
    narrow: bool,
) -> Drawing {
    let (_, wholes) = all;
    let whole = std::slice::from_ref(all);
    let known = known(wholes);
    let top = top(whole, n, narrow || !plot.x.marks().is_empty());
    let height = if narrow { 132.0 } else { 168.0 };
    let largest = known.iter().map(|(_, v)| *v);
    let scale = Scale::over(plot.unit, largest, 3.0, (top, height));
    let last = last(plot, wholes, n);
    // in a wide box the last column has its parts and its whole beside it, each with its name
    let mut beside: Vec<Vec<Part>> = Vec::new();
    if let (Some(Value::Whole(_) | Value::Part(..)), Some((.., whole)), false) =
        (wholes.last(), &last, narrow)
    {
        beside.extend(
            parts
                .iter()
                .filter_map(|(name, values)| label(name, values)),
        );
        beside.push([vec![("word", "all ".to_owned())], whole.clone()].concat());
    }
    let right = match &last {
        _ if narrow => 0.0,
        Some((k, _, label)) if beside.is_empty() && k + 1 == n => width(label) + 12.0,
        None if !plot.x.has_newest() => 0.0,
        _ if beside.is_empty() => 136.0,
        _ => beside.iter().map(|label| width(label)).fold(0.0, f64::max) + 12.0,
    };
    let class = if narrow { "ch-stack n" } else { "ch-stack" };
    let mut drawing = Drawing::new(narrow, class, scale.room().max(44.0), right);
    drawing.keep_to_columns(n, BAR);
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    let mut places = Vec::new();
    let path = |(class, _): &(&'static str, Form)| Path::line((*class).to_owned(), String::new());
    let mut paths: Vec<Path> = looks.iter().map(path).collect();
    for (k, whole) in wholes.iter().enumerate() {
        let Some(sum) = whole.number() else { continue };
        if let Value::Low(_) = whole {
            drawing.low(slot(k, n, BAR), &scale, sum);
            continue;
        }
        let of_part = |(_, values): &Column| values.get(k).and_then(Value::number).unwrap_or(0.0);
        let shares: Vec<(f64, f64)> = parts.iter().map(|part| (of_part(part), 1.0)).collect();
        let mut floor = scale.floor();
        places.clear();
        // a period that still runs is an outline, with its parts in a thinner column
        let wide = if let Value::Part(..) = whole {
            drawing.marks.push(Mark::Rect {
                x: slot(k, n, BAR),
                y: Px(floor - scale.height_of(sum)),
                height: Px(scale.height_of(sum)),
                class: "bar-part",
            });
            BAR / 2.0
        } else {
            BAR
        };
        let heights = portions(&shares, scale.height_of(sum));
        let half = wide / 2.0 / index(n);
        let across = (centre(k, n) - half, centre(k, n) + half);
        let down = |y: f64| 1.0 - (scale.floor() - y) / scale.height;
        for (path, height) in paths.iter_mut().zip(heights) {
            let under = floor;
            floor -= height;
            places.push(floor + height / 2.0);
            if height > 0.0 && path.class == "hatchbox" {
                // a path is stretched with its plot, and its hatch would be too
                drawing.marks.push(Mark::Rect {
                    x: slot(k, n, wide),
                    y: Px(floor),
                    height: Px(height),
                    class: "hatchbox",
                });
            } else if height > 0.0 {
                path.d.push_str(&block(across, (down(floor), down(under))));
            }
        }
        places.push(floor);
    }
    drawing.push_paths((scale.floor() - scale.height, scale.height), paths);
    let newest = last.as_ref().map(|(_, v, _)| *v);
    if beside.is_empty() {
        if let Some(last) = last {
            label_last(&mut drawing, &scale, top, n, narrow, last);
        }
    } else {
        let places = spread(&places, 15.0, top, scale.floor());
        for (label, y) in beside.into_iter().zip(places) {
            drawing.write(Text {
                x: Pc(1.0),
                dx: Px(10.0),
                y: Px(y + 4.0),
                anchor: Anchor::Start,
                class: "",
                parts: label,
            });
        }
    }
    say_gaps(&mut drawing, whole, n, (top, scale.height));
    label_marks(&mut drawing, &scale, plot, wholes);
    label_largest(&mut drawing, &scale, &known, newest, n);
    plot.x.draw(&mut drawing, n, scale.floor());
    let columns: Vec<Column> = parts.iter().chain(whole).cloned().collect();
    let lit = lit(&scale, wholes, BAR);
    draw_hits(&mut drawing, plot, (&columns, n), (top, scale.floor()), lit);
    drawing
}

/// The name of a part and its last value. The number stays whole, and the name takes the room that it leaves.
fn label(name: &str, values: &[Value]) -> Option<Vec<Part>> {
    const ROOM: f64 = 228.0;
    let last = number(values.last()?.number()?);
    let label = |longest: usize| {
        let name = format!("{} ", cut(name, longest));
        vec![("word", name), ("val", last.clone())]
    };
    let fits = (4..=30).rev().map(label).find(|label| width(label) <= ROOM);
    Some(fits.unwrap_or_else(|| label(3)))
}
