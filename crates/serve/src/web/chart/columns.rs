//! Columns: one per period, from 0. More periods than a page has room for as columns are a line.

use super::axis::{centre, index};
use super::draw::{
    Across, Anchor, Drawing, Hatch, Mark, OVER, Part, Path, Pc, Px, Scale, Text, block, width,
};
use super::hit::draw_hits;
use super::lines::series;
use super::{
    Chart, Column, Frame, LOW, Plot, Series, THEN, Then, Value, alone, nothing, number, numbers,
    plotted, say_gaps, shown, silent,
};

/// A column is this part of its period.
pub(super) const BAR: f64 = 0.62;

/// The columns that the eye tells apart: more of them are a line.
const MOST: usize = 100;

/// Columns from 0, with the last and the largest value beside them. The smallest has no label: it would cover the
/// columns at its sides.
pub fn columns(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]) -> Chart {
    columns_against(frame, plot, values, None)
}

/// `columns` with the numbers of another period.
pub fn columns_against(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    values: &[Value],
    then: Option<&Then<'_>>,
) -> Chart {
    let then = then.and_then(|then| then.column(0));
    let n = values.len();
    if n == 0 {
        return nothing(frame);
    }
    if n > MOST {
        let line = Series {
            name: plot.unit,
            values: values.to_vec(),
        };
        let then = then.map(|(name, values)| (name, shown(&values, n)));
        let then = then.as_ref().map(|(name, values)| Series {
            name,
            values: values.clone(),
        });
        let lines: Vec<Series<'_>> = std::iter::once(line).chain(then).collect();
        return series(frame, plot, &lines);
    }
    let column = [(plot.unit.to_owned(), shown(values, n))];
    let numbers = numbers(frame, plot, n, &column);
    if let Some(alone) = alone(frame, plot, &column, &numbers) {
        return alone;
    }
    let forms = [false, true].map(|narrow| draw(plot, &column, then.as_ref(), n, narrow));
    let key = then.map(|(name, _)| (THEN, name));
    plotted(frame, plot, key.into_iter().collect(), forms, numbers)
}

fn draw(
    plot: &Plot<'_>,
    column: &[Column; 1],
    then: Option<&Column>,
    n: usize,
    narrow: bool,
) -> Drawing {
    let [(_, values)] = column;
    let known = known(values);
    let top = top(column, n, narrow || !plot.x.marks().is_empty());
    let height = if narrow { 120.0 } else { 150.0 };
    let largest = known.iter().map(|(_, v)| *v).chain(numbers_of(then));
    let scale = Scale::over(plot.unit, largest, 3.0, (top, height));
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
    drawing.keep_to_columns(n, BAR);
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    bars(&mut drawing, &scale, values, BAR);
    if let Some((_, then)) = then {
        marks_of_then(&mut drawing, &scale, then, BAR);
    }
    let newest = last.as_ref().map(|(_, v, _)| *v);
    if let Some(last) = last {
        label_last(&mut drawing, &scale, top, n, narrow, last);
    }
    // after that label, which has its place first
    say_gaps(&mut drawing, column, n, (top, scale.height));
    label_marks(&mut drawing, &scale, plot, values);
    label_largest(&mut drawing, &scale, &known, newest, n);
    plot.x.draw(&mut drawing, n, scale.floor());
    let lit = lit(&scale, values, BAR);
    let columns: Vec<Column> = column.iter().chain(then).cloned().collect();
    draw_hits(&mut drawing, plot, (&columns, n), (top, scale.floor()), lit);
    drawing
}

/// The numbers of a series that stands against another one.
pub(super) fn numbers_of(then: Option<&Column>) -> impl Iterator<Item = f64> + '_ {
    let values = then.into_iter().flat_map(|(_, values)| values);
    values.filter_map(Value::number)
}

/// The numbers of another period: a mark over the column of each, a little wider than it, whose middle is the number.
pub(super) fn marks_of_then(drawing: &mut Drawing, scale: &Scale, then: &[Value], wide: f64) {
    const HALF: f64 = 1.5;
    let (n, top) = (then.len(), scale.floor() - scale.height);
    let half = (wide + 0.2) / 2.0 / index(n);
    let mark = |(k, value): (usize, &Value)| {
        let y = scale.y(value.number()?);
        let down = |y: f64| (y - top) / scale.height;
        let across = (centre(k, n) - half, centre(k, n) + half);
        Some(block(across, (down(y - HALF), down(y + HALF))))
    };
    let marks: String = then.iter().enumerate().filter_map(mark).collect();
    let marks = [Path::line("then".to_owned(), marks)];
    drawing.push_paths((top, scale.height), marks);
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
    // before a gap it stands over its own column and those before it: beside the plot, or in the empty place, it would name
    // that
    let over = !narrow
        && k + 1 < n
        && drawing.write_if_free(Text {
            x: Pc(index(k + 1) / index(n)),
            dx: Px(0.0),
            y: Px(scale.y(v) - 4.0),
            anchor: Anchor::End,
            class: "halo",
            parts: label.clone(),
        });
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

/// One column for each value, `wide` of its period. The whole ones are one path, and those of low coverage one group: the
/// page keeps its bytes (docs/spec/web.md#speed).
pub(super) fn bars(drawing: &mut Drawing, scale: &Scale, values: &[Value], wide: f64) {
    let (mut path, mut low) = (String::new(), Vec::new());
    for (k, value) in values.iter().enumerate() {
        let Some(v) = value.number() else { continue };
        let x = slot(k, values.len(), wide);
        let height = scale.height_of(v);
        let y = scale.floor() - height;
        match value {
            Value::Low(_) => low.push(Hatch {
                x,
                y: Px(y),
                height: Px(height),
                title: String::new(),
            }),
            // the outline stands half a pixel inside, on whole pixels
            Value::Part(..) => drawing.marks.push(Mark::Rect {
                x,
                y: Px(y + 0.5),
                height: Px((height - 0.5).max(0.0)),
                class: "bar-part",
            }),
            _ => {
                let middle = centre(k, values.len());
                let half = wide / 2.0 / index(values.len());
                let top = 1.0 - height / scale.height;
                path.push_str(&block((middle - half, middle + half), (top, 1.0)));
            }
        }
    }
    if !low.is_empty() {
        drawing.has_low = true;
        drawing.marks.push(Mark::Hatches("hatchbox lowbar", low));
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
