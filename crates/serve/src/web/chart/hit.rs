//! The value under a pointer (docs/spec/web.md#no-script). Each period of a chart has a target over its whole height,
//! painted after every mark, so no column covers the words of another one. Under a pointer, and after a tap, the
//! stylesheet lights the mark of the period and shows its words: no script, and no stop of the keyboard, which has the
//! same values in "The numbers".

use super::axis::{centre, index};
use super::draw::{Across, Drawing, Pc, Px, cut, width};
use super::{Column, Plot, Value, number, silent};

/// The height of a line of the words, and the room around them.
const LINE: f64 = 16.0;
const PAD: f64 = 12.0;
/// The room between a name and its value.
const BETWEEN: f64 = 16.0;
/// The characters of a name at most.
const NAME: usize = 28;
/// A target with fewer pixels than this is one that a finger cannot choose: "The numbers" have the values of such a
/// chart, and its page keeps its bytes.
pub(super) const LEAST: f64 = 4.0;
/// The targets of the small charts of one figure at most (start value): more of them take the bytes of the page.
const MOST: usize = 100;
/// The box of a chart on a phone of 390 px, where a finger chooses.
const PHONE: f64 = 358.0;

pub(super) struct Hit {
    pub x: Across,
    pub y: Px,
    pub height: Px,
    /// The mark that lights: its place along the plot, its first pixel and its height. A period with no value has none.
    pub lit: Option<(Across, Px, Px)>,
    pub tip: Tip,
}

/// The words of a period: a box, and its lines, in pixels from the place `at` of the plot and the height `y`.
pub(super) struct Tip {
    pub at: Pc,
    /// The first pixel of the box.
    pub from: Px,
    pub wide: Px,
    /// Where a name starts, and where a value ends.
    pub start: Px,
    pub end: Px,
    pub y: Px,
    pub height: Px,
    pub lines: Vec<Line>,
}

pub(super) struct Line {
    pub y: Px,
    pub name: String,
    /// Empty for words alone.
    pub value: String,
}

/// Whether each of the `n` periods has a target: a finger can choose it.
pub(super) fn has_targets(drawing: &Drawing, n: usize) -> bool {
    let phone = drawing.widest.map_or(PHONE, |widest| widest.0.min(PHONE));
    let plot_of_phone = drawing.plot() + (phone - drawing.smallest).max(0.0);
    plot_of_phone >= LEAST * index(n)
}

/// Whether `charts` small charts of `n` periods each have targets.
pub(super) fn have_targets(charts: usize, n: usize) -> bool {
    charts * n <= MOST
}

/// The targets of the `n` periods of `columns`, from `top` to `floor`; `lit` gives the mark of a period.
pub(super) fn draw_hits(
    drawing: &mut Drawing,
    plot: &Plot<'_>,
    (columns, n): (&[Column], usize),
    (top, floor): (f64, f64),
    lit: impl Fn(usize) -> Option<(Across, f64, f64)>,
) {
    if !has_targets(drawing, n) {
        return;
    }
    for k in 0..n {
        let lit = lit(k);
        let over = lit.map_or(top, |(_, y, _)| y);
        let lines = fitting(drawing, said(plot, columns, k));
        let tip = Tip::over(drawing, centre(k, n), over, 0.0, lines);
        drawing.hits.push(Hit {
            x: Across::Share(Pc(index(k) / index(n)), Pc(1.0 / index(n))),
            y: Px(top),
            height: Px(floor - top),
            lit: lit.map(|(x, y, height)| (x, Px(y), Px(height))),
            tip,
        });
    }
}

/// What the chart says of period `k`: the period, then each value with its name, then why a value is not whole. A chart
/// of one series has its value beside the period.
fn said(plot: &Plot<'_>, columns: &[Column], k: usize) -> Vec<(String, String)> {
    let period = plot.x.said(k);
    if let Some(why) = silent(columns, k) {
        return vec![(period, String::new()), (why.to_owned(), String::new())];
    }
    let values: Vec<(&str, &Value)> = columns
        .iter()
        .filter_map(|(name, values)| Some((name.as_str(), values.get(k)?)))
        .collect();
    let written = |value: &Value| match value {
        Value::None(words) => (*words).to_owned(),
        Value::Whole(v) | Value::Part(v, _) | Value::Low(v) => number(*v),
    };
    let mut lines = match values.as_slice() {
        [(_, value)] => vec![(period, written(value))],
        many => {
            let named = many
                .iter()
                .map(|(name, value)| (cut(name, NAME), written(value)));
            std::iter::once((period, String::new()))
                .chain(named)
                .collect()
        }
    };
    let mut notes: Vec<&str> = Vec::new();
    for (_, value) in values {
        let note = value.number().and_then(|_| value.note());
        notes.extend(note.filter(|note| !notes.contains(note)));
    }
    lines.extend(
        notes
            .into_iter()
            .map(|note| (note.to_owned(), String::new())),
    );
    lines
}

/// `lines` in the smallest box of the drawing: a value stays whole, so its name gives way.
fn fitting(drawing: &Drawing, lines: Vec<(String, String)>) -> Vec<(String, String)> {
    let room = drawing.left + drawing.plot() + drawing.right - 2.0 * PAD;
    let fit = |(name, value): (String, String)| {
        let whole = name.chars().count();
        let mut names = (whole.min(3)..=whole)
            .rev()
            .map(|longest| cut(&name, longest));
        let fits = names.find(|name| line_width(name, &value) <= room);
        (fits.unwrap_or_else(|| cut(&name, 3)), value)
    };
    lines.into_iter().map(fit).collect()
}

fn line_width(name: &str, value: &str) -> f64 {
    let between = if value.is_empty() { 0.0 } else { BETWEEN };
    width(&[("", name.to_owned()), ("val", value.to_owned())]) + between
}

impl Tip {
    /// The words `lines` over the pixel `over`, from the pixel `least` on, with their middle at `middle` (a fraction of
    /// the plot), or as near to it as the smallest box lets them.
    pub(super) fn over(
        drawing: &Drawing,
        middle: f64,
        over: f64,
        least: f64,
        lines: Vec<(String, String)>,
    ) -> Tip {
        let wide = lines.iter().map(|(name, value)| line_width(name, value));
        let wide = wide.fold(0.0, f64::max) + 2.0 * PAD;
        // the pixels from `middle` to the box are those of the smallest box, so a larger one holds it too
        let (left, plot, right) = (drawing.left, drawing.plot(), drawing.right);
        let at = middle * plot;
        let (first, last) = (-left, plot + right - wide);
        let from = at - wide / 2.0;
        // words that are wider than their box leave it on the side that has more of the page
        let from = if middle > 0.5 {
            from.max(first).min(last)
        } else {
            from.min(last).max(first)
        };
        let from = from - at;
        let height = lines.iter().fold(PAD, |height, _| height + LINE);
        let y = (over - height - 6.0).max(least);
        let mut line = 0.0;
        let lines = lines.into_iter().map(|(name, value)| {
            line += LINE;
            Line {
                y: Px(line + 2.0),
                name,
                value,
            }
        });
        Tip {
            at: Pc(middle),
            from: Px(from),
            wide: Px(wide),
            start: Px(from + PAD),
            end: Px(from + wide - PAD),
            y: Px(y),
            height: Px(height),
            lines: lines.collect(),
        }
    }
}
