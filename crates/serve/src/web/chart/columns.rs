//! Columns: one per period, from 0.

use super::axis::{centre, index};
use super::draw::{Across, Anchor, Drawing, Mark, Part, Pc, Px, Scale, Text, width};
use super::{Frame, LOW, Plot, Value, figure, gaps, nothing, number, numbers, shown, silent};
use crate::web::html::Html;

/// A column is this part of its period.
const BAR: f64 = 0.62;

/// Columns from 0, with the last and the largest value beside them. The smallest has no label: it would cover the
/// columns at its sides.
pub fn columns(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]) -> Html {
    let n = values.len();
    if n == 0 {
        return nothing(frame);
    }
    let column = [(plot.unit.to_owned(), shown(values, n))];
    let forms = [false, true].map(|narrow| draw(plot, &column, n, narrow));
    figure(frame, plot, n, forms, numbers(frame, plot, n, &column))
}

fn draw(plot: &Plot<'_>, column: &[(String, Vec<Value>); 1], n: usize, narrow: bool) -> Drawing {
    let [(_, values)] = column;
    let known: Vec<(usize, f64)> = values
        .iter()
        .enumerate()
        .filter_map(|(k, v)| v.number().map(|v| (k, v)))
        .collect();
    let gaps = gaps(n, |k| silent(column, k));
    let top = if narrow || !gaps.is_empty() {
        24.0
    } else {
        12.0
    };
    let scale = Scale::over(
        known.iter().fold(0.0, |most, (_, v)| v.max(most)),
        known.iter().all(|(_, v)| v.fract() == 0.0),
        3.0,
        top,
        if narrow { 120.0 } else { 150.0 },
    );
    let last = known
        .last()
        .map(|(k, v)| (*k, *v, last_label(plot, values, *k, *v, n)));
    let right = match &last {
        Some((k, _, label)) if !narrow && k + 1 == n => (width(label) + 12.0).max(112.0),
        _ if narrow => 0.0,
        _ => 136.0,
    };
    let left = scale.room().max(if narrow { 40.0 } else { 44.0 });
    let class = if narrow { "ch-cols n" } else { "ch-cols" };
    let mut drawing = Drawing::new(narrow, class, left, right);
    drawing.scale = scale.words();
    scale.grid(&mut drawing);

    for (first, last, words) in gaps {
        let title = format!("{} to {} · {words}", plot.x.key(first), plot.x.key(last));
        let span = (index(first) / index(n), index(last + 1) / index(n));
        drawing.gap(span, top, scale.height, words, title);
    }
    for (k, value) in values.iter().enumerate() {
        let Some(v) = value.number() else { continue };
        let note = value
            .note()
            .map(|words| format!(" · {words}"))
            .unwrap_or_default();
        let title = format!("{} · {} {}{note}", plot.x.key(k), number(v), plot.unit);
        let x = Across::Share(Pc(centre(k, n) - BAR / 2.0 / index(n)), Pc(BAR / index(n)));
        // a count that is not zero is never drawn as nothing
        let height = if v == 0.0 {
            0.0
        } else {
            (scale.floor() - scale.y(v)).max(1.0)
        };
        let y = scale.floor() - height;
        match value {
            Value::Low(v) => drawing.low(x, &scale, *v, title),
            // the outline stands half a pixel inside, on whole pixels
            Value::Part(..) => drawing.marks.push(Mark::Rect {
                x,
                y: Px(y + 0.5),
                height: Px((height - 0.5).max(0.0)),
                class: "bar-part",
                title,
            }),
            _ => drawing.marks.push(Mark::Rect {
                x,
                y: Px(y),
                height: Px(height),
                class: "bar",
                title,
            }),
        }
    }
    if let Some((k, v, label)) = last {
        // before a gap it stands over its own column: beside the plot it would name the hatch
        let over = !narrow
            && k + 1 < n
            && drawing.beside(Pc(centre(k, n)), scale.y(v) - 4.0, "halo", &label);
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
        let largest = known.iter().max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((k, most)) = largest.filter(|(_, most)| *most != v) {
            let label = [("val", number(*most))];
            drawing.beside(Pc(centre(*k, n)), scale.y(*most) - 4.0, "halo", &label);
        }
    }
    plot.x.draw(&mut drawing, n, scale.floor());
    drawing
}

/// The last value: "so far" for a part of a period, its period when a gap follows it. Before a gap there is no room for
/// "low coverage" too: the key names the hatch.
fn last_label(plot: &Plot<'_>, values: &[Value], k: usize, v: f64, n: usize) -> Vec<Part> {
    let mut parts = vec![("val", number(v))];
    match values.get(k) {
        Some(Value::Part(..)) => parts.push(("word", " so far".to_owned())),
        Some(Value::Low(_)) if k + 1 == n => parts.push(("word", format!(" {LOW}"))),
        _ => {}
    }
    if k + 1 < n {
        parts.push(("word", " on ".to_owned()));
        parts.push(("val", plot.x.short(k)));
    }
    parts
}
