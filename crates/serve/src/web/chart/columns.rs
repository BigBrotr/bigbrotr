//! Columns: one per period, from 0.

use super::axis::{centre, index};
use super::draw::{
    Across, Anchor, Drawing, Hatch, Mark, OVER, Part, Path, Pc, Px, Scale, Text, block, width,
};
use super::hit::{draw_hits, has_targets};
use super::{
    Chart, Column, Frame, LOW, Plot, Value, draw_gaps, nothing, number, numbers, plotted, shown,
    silent,
};

/// A column is this part of its period.
pub(super) const BAR: f64 = 0.62;

/// Columns from 0, with the last and the largest value beside them. The smallest has no label: it would cover the
/// columns at its sides.
pub fn columns(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]) -> Chart {
    let n = values.len();
    if n == 0 {
        return nothing(frame);
    }
    let column = [(plot.unit.to_owned(), shown(values, n))];
    let forms = [false, true].map(|narrow| draw(plot, &column, n, narrow));
    let numbers = numbers(frame, plot, n, &column);
    plotted(frame, plot, Vec::new(), forms, numbers)
}

fn draw(plot: &Plot<'_>, column: &[Column; 1], n: usize, narrow: bool) -> Drawing {
    let [(_, values)] = column;
    let known = known(values);
    let top = top(column, n, narrow || !plot.x.marks().is_empty());
    let scale = Scale::over(
        known.iter().map(|(_, v)| *v),
        3.0,
        top,
        if narrow { 120.0 } else { 150.0 },
    );
    let last = last(plot, values, n);
    let right = match &last {
        Some((k, _, label)) if !narrow && k + 1 == n => (width(label) + 12.0).max(112.0),
        _ if narrow => 0.0,
        None if !plot.x.has_newest() => 0.0,
        _ => 136.0,
    };
    let left = scale.room().max(if narrow { 40.0 } else { 44.0 });
    let class = if narrow { "ch-cols n" } else { "ch-cols" };
    let mut drawing = Drawing::new(narrow, class, left, right);
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    bars(&mut drawing, &scale, values, BAR);
    let newest = last.as_ref().map(|(_, v, _)| *v);
    if let Some(last) = last {
        label_last(&mut drawing, &scale, top, n, narrow, last);
    }
    // the words of a gap that find that label in their place stand in the key
    draw_gaps(&mut drawing, column, n, (top, scale.height));
    label_marks(&mut drawing, &scale, plot, values);
    label_largest(&mut drawing, &scale, &known, newest, n);
    plot.x.draw(&mut drawing, n, scale.floor());
    let lit = lit(&scale, values, BAR);
    draw_hits(&mut drawing, plot, (column, n), (top, scale.floor()), lit);
    drawing
}

/// The column of each period that has one, as `bars` draws it.
pub(super) fn lit(
    scale: &Scale,
    values: &[Value],
    wide: f64,
) -> impl Fn(usize) -> Option<(Across, f64, f64)> {
    move |k| {
        let height = scale.height_of(values.get(k)?.number()?);
        Some((slot(k, values.len(), wide), scale.floor() - height, height))
    }
}

/// The label of the last value: a period, its value and its words.
pub(super) type Last = (usize, f64, Vec<Part>);

/// The last value stands beside the plot, and in a narrow box over it.
pub(super) fn label_last(
    drawing: &mut Drawing,
    scale: &Scale,
    top: f64,
    n: usize,
    narrow: bool,
    (k, v, label): Last,
) {
    // before a gap it stands over its own column: beside the plot it would name the hatch
    let over =
        !narrow && k + 1 < n && drawing.beside(Pc(centre(k, n)), scale.y(v) - 4.0, "halo", &label);
    let (dx, y, anchor) = if narrow {
        (-1.0, top - 8.0, Anchor::End)
    } else {
        (10.0, scale.y(v) + 4.0, Anchor::Start)
    };
    if !over {
        drawing.write(Text {
            x: Pc(1.0),
            dx: Px(dx),
            y: Px(y),
            anchor,
            class: "",
            parts: label,
        });
    }
}

/// The words of the marked buckets over the plot, each with a line down to its column: beside a column they would cover the
/// next one. Two buckets near each other have their words in two rows.
pub(super) fn label_marks(drawing: &mut Drawing, scale: &Scale, plot: &Plot<'_>, values: &[Value]) {
    const ROW: f64 = 15.0;
    let top = scale.floor() - scale.height;
    for (k, words) in plot.x.marks() {
        let x = Pc(centre(*k, values.len()));
        let label = [("", (*words).to_owned())];
        let rows = [top - OVER, top - OVER + ROW];
        let Some(y) = rows
            .into_iter()
            .find(|y| drawing.beside(x, *y, "note", &label))
        else {
            continue;
        };
        let value = values.get(*k).and_then(Value::number).unwrap_or(0.0);
        let column = scale.y(value) - 2.0;
        if y + 4.0 < column {
            drawing.marks.push(Mark::Vertical {
                x,
                y0: Px(y + 4.0),
                y1: Px(column),
                class: "axis",
            });
        }
    }
}

/// The largest value stands over its column, where the label of the newest one does not say it.
pub(super) fn label_largest(
    drawing: &mut Drawing,
    scale: &Scale,
    known: &[(usize, f64)],
    newest: Option<f64>,
    n: usize,
) {
    let largest = known.iter().max_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((k, most)) = largest.filter(|(_, most)| Some(*most) != newest) {
        let label = [("val", number(*most))];
        drawing.beside(Pc(centre(*k, n)), scale.y(*most) - 4.0, "halo", &label);
    }
}

/// The periods that have a value.
pub(super) fn known(values: &[Value]) -> Vec<(usize, f64)> {
    let values = values.iter().enumerate();
    values
        .filter_map(|(k, v)| v.number().map(|v| (k, v)))
        .collect()
}

/// The room over the plot: for the words of a gap, and in a narrow box for the last value.
pub(super) fn top(columns: &[Column], n: usize, narrow: bool) -> f64 {
    if narrow || (0..n).any(|k| silent(columns, k).is_some()) {
        24.0
    } else {
        12.0
    }
}

/// Where the column of period `k` stands, `wide` of the period.
pub(super) fn slot(k: usize, n: usize, wide: f64) -> Across {
    Across::Share(
        Pc(centre(k, n) - wide / 2.0 / index(n)),
        Pc(wide / index(n)),
    )
}

/// One column for each value, `wide` of its period. Where no pointer chooses a period, the whole ones are one path, and
/// those of low coverage one group: the page keeps its bytes (docs/spec/web.md#speed).
pub(super) fn bars(drawing: &mut Drawing, scale: &Scale, values: &[Value], wide: f64) {
    let is_one_path = !has_targets(drawing, values.len());
    let (mut path, mut low) = (String::new(), Vec::new());
    for (k, value) in values.iter().enumerate() {
        let Some(v) = value.number() else { continue };
        let x = slot(k, values.len(), wide);
        let height = scale.height_of(v);
        let y = scale.floor() - height;
        match value {
            Value::Low(_) if is_one_path => low.push(Hatch {
                x,
                y: Px(y),
                height: Px(height),
                title: String::new(),
            }),
            Value::Low(v) => drawing.low(x, scale, *v),
            // the outline stands half a pixel inside, on whole pixels
            Value::Part(..) => drawing.marks.push(Mark::Rect {
                x,
                y: Px(y + 0.5),
                height: Px((height - 0.5).max(0.0)),
                class: "bar-part",
            }),
            _ if is_one_path => {
                let middle = centre(k, values.len());
                let half = wide / 2.0 / index(values.len());
                let top = 1.0 - height / scale.height;
                path.push_str(&block((middle - half, middle + half), (top, 1.0)));
            }
            _ => drawing.marks.push(Mark::Rect {
                x,
                y: Px(y),
                height: Px(height),
                class: "bar",
            }),
        }
    }
    if !low.is_empty() {
        drawing.unnamed.push(LOW);
        drawing.marks.push(Mark::Hatches(low));
    }
    let field = (scale.floor() - scale.height, scale.height);
    drawing.push_paths(field, [Path::line("bar".to_owned(), path)]);
}

/// The last value: "so far" or "in part" for a part of a period, its period when a gap follows it. Before a gap there is
/// no room for "low coverage" too: the key names the hatch.
pub(super) fn last(plot: &Plot<'_>, values: &[Value], n: usize) -> Option<Last> {
    let (k, v) = known(values).pop().filter(|_| plot.x.has_newest())?;
    let mut parts = vec![("val", number(v))];
    let value = values.get(k);
    if let Some(words) = value.and_then(Value::of_part) {
        parts.push(("word", format!(" {words}")));
    } else if let Some(Value::Low(_)) = value.filter(|_| k + 1 == n) {
        parts.push(("word", format!(" {LOW}")));
    }
    if k + 1 < n {
        parts.push(("word", plot.x.joint().to_owned()));
        parts.push(("val", plot.x.short(k)));
    }
    Some((k, v, parts))
}
