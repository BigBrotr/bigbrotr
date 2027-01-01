//! The pictures of a page, as SVG: the field of relays, the days of a copy, one count over time, the parts of a whole.
//! Each has the room that the style gives it: one step is one unit wide, the height is 100.

use bigbrotr_core::num;

use crate::markup::Markup;
use crate::page::{Layers, Series, Sign, Where, whole};
use crate::say::{self, Unit};

/// The pattern of a time without data, once in each page.
pub(crate) const HATCH: &str = r##"<svg class="vh" aria-hidden="true"><defs><pattern id="hatch" width="4" height="4" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><rect width="1" height="4" fill="#817B94"/></pattern></defs></svg>"##;

pub(crate) fn real(n: usize) -> f64 {
    num::float(whole(n))
}

/// Runs of equal neighbours: start, length, value.
fn runs<T: PartialEq + Copy>(items: impl Iterator<Item = T>) -> Vec<(usize, usize, T)> {
    let mut out: Vec<(usize, usize, T)> = Vec::new();
    for (i, item) in items.enumerate() {
        match out.last_mut() {
            Some((_, length, last)) if *last == item => *length += 1,
            _ => out.push((i, 1, item)),
        }
    }
    out
}

/// One square for each relay. The more relays, the smaller the squares, so that a field is never taller than wide.
pub(crate) fn field(field: &Where, out: &mut Markup) {
    let relays = &field.relays;
    let (columns, pixels) = match relays.len() {
        0..=100 => (24, 18),
        101..=600 => (36, 18),
        601..=2600 => (72, 9),
        _ => (108, 6),
    };
    let label: Vec<String> = field
        .counted()
        .map(|(bit, n)| format!("{n} {}", bit.text))
        .collect();
    out.raw("<svg").attr(
        "viewBox",
        &format!("0 0 {columns} {}", relays.len().div_ceil(columns)),
    );
    if field.small || relays.len() <= 600 {
        out.attr(
            "width",
            &(columns * pixels / if field.small { 2 } else { 1 }).to_string(),
        );
    }
    out.raw(r#" role="img""#)
        .attr("aria-label", &format!("Relays: {}", label.join(", ")))
        .raw(">");
    for (sign, _, _) in &field.key {
        // start and length of each run of the sign in a row of the field
        let mut squares = Vec::new();
        for (y, row) in relays.chunks(columns).enumerate() {
            let runs = runs(row.iter().copied()).into_iter();
            squares.extend(runs.filter(|run| run.2 == *sign).map(|(x, w, _)| (x, y, w)));
        }
        let classes: &[&'static str] = match sign {
            Sign::Yes => &[""],
            Sign::Part => &["half"],
            Sign::Was => &["", "hole"],
            Sign::Refuses => &["", "slot"],
            Sign::No | Sign::NoAnswer | Sign::Error => &["no"],
            Sign::Unknown => &["not"],
        };
        for class in classes.iter().filter(|_| !squares.is_empty()) {
            out.raw("<path").class(class).raw(r#" d=""#);
            for (x, y, w) in &squares {
                if *sign == Sign::Unknown {
                    out.raw("M")
                        .number(real(*x) + 0.2)
                        .raw(" ")
                        .number(real(*y) + 0.8);
                    for i in 0..*w {
                        out.raw(if i == 0 { "l.6-.6" } else { "m.4.6l.6-.6" });
                    }
                } else {
                    out.raw("M")
                        .number(real(*x))
                        .raw(" ")
                        .number(real(*y) + 0.5);
                    out.raw("h").number(real(*w));
                }
            }
            out.raw(r#""/>"#);
        }
    }
    out.raw("</svg>");
}

fn hatch(runs: impl Iterator<Item = (usize, usize)>, len: usize, out: &mut Markup) {
    let percent = |n: usize| format!("{:.3}%", 100.0 * real(n) / real(len));
    for (start, length) in runs {
        out.raw("<rect")
            .attr("x", &percent(start))
            .attr("width", &percent(length));
        out.raw(r#" height="100%" fill="url(#hatch)"/>"#);
    }
}

fn open_steps(len: usize, out: &mut Markup) {
    out.raw("<svg")
        .attr("viewBox", &format!("0 0 {len} 100"))
        .raw(r#" preserveAspectRatio="none">"#);
}

/// `M0 28h3V100h-3z`, an area of `w` steps from `x` that is `height` of 100 tall.
fn area(x: f64, w: f64, top: f64, bottom: f64, out: &mut Markup) {
    out.raw("M")
        .number(x)
        .raw(" ")
        .number(top)
        .raw("h")
        .number(w);
    out.raw("V").number(bottom).raw("h").number(-w).raw("z");
}

/// One sign for each day. Of a copy the days on which it was found are strong; of a relay, which is online on most days,
/// the others are.
pub(crate) fn days(signs: &[Sign], out: &mut Markup) {
    let of_relay = signs
        .iter()
        .any(|s| matches!(s, Sign::NoAnswer | Sign::Error | Sign::Refuses));
    let days = |sign| signs.iter().filter(|s| **s == sign).count();
    let checked = signs.len() - days(Sign::Unknown);
    let word = if of_relay { "online" } else { "found" };
    let label = format!("{word} on {} of {checked} days", days(Sign::Yes));
    out.raw(r#"<svg class="strip low" role="img""#)
        .attr("aria-label", &label)
        .raw(">");
    let runs = runs(signs.iter().copied());
    let gaps = runs.iter().filter(|run| run.2 == Sign::Unknown);
    hatch(gaps.map(|run| (run.0, run.1)), signs.len(), out);
    open_steps(signs.len(), out);
    for (start, length, sign) in runs {
        let (class, top) = match sign {
            Sign::Unknown => continue,
            Sign::Yes if of_relay => ("up", 72.0),
            Sign::Yes | Sign::Part => ("has", 0.0),
            Sign::Was | Sign::No => ("up", 72.0),
            Sign::Refuses | Sign::Error => ("dn", 40.0),
            Sign::NoAnswer => ("dn", 0.0),
        };
        out.raw("<path").class(class).raw(r#" d=""#);
        area(real(start), real(length), top, 100.0, out);
        out.raw(r#""/>"#);
    }
    out.raw("</svg></svg>");
}

/// The steps for which a drawing of `len` of them has room: two months are no two walls, they stand at the left.
fn room(len: usize) -> usize {
    len.max(12)
}

/// The size of a drawing of a count over time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    /// In a row of a list.
    Low,
    /// In a row of a table of counts.
    Row,
    /// Alone, with a scale.
    Tall,
}

pub(crate) fn series(series: &Series, size: Size, out: &mut Markup) {
    let len = series.values.len();
    let most = series.most().max(f64::MIN_POSITIVE);
    // a line goes from its lowest to its highest value, an area begins at zero
    let least = series.values.iter().flatten().fold(most, |a, b| a.min(*b));
    let (low, high) = match (series.line, most - least) {
        (false, _) => (0.0, most * 1.02),
        // a share has its end at 100 %
        (true, 0.0) if series.unit == Unit::Share => (0.0, SHARES),
        (true, 0.0) => (0.0, most * 2.0),
        (true, range) => (least - 0.12 * range, most + 0.06 * range),
    };
    let y = |v: f64| 100.0 - 100.0 * (v - low) / (high - low);
    let class = match size {
        Size::Low => "strip low",
        Size::Row => "strip",
        Size::Tall => "strip tall",
    };
    let label = format!("most {}", say::amount(series.most(), series.unit));
    out.raw("<svg")
        .class(class)
        .raw(r#" role="img""#)
        .attr("aria-label", &label)
        .raw(">");
    let gaps = runs(series.values.iter().map(Option::is_none)).into_iter();
    hatch(
        gaps.filter(|run| run.2).map(|run| (run.0, run.1)),
        room(len),
        out,
    );
    if size == Size::Tall {
        let is_there = |value: &f64| series.unit != Unit::Share || *value < 1.001;
        for value in scale(low, high).into_iter().filter(is_there) {
            let at = format!("{:.2}%", y(value));
            out.raw(r#"<line x2="100%""#)
                .attr("y1", &at)
                .attr("y2", &at)
                .raw("/>");
            out.raw(r#"<text x="-8" dy="4""#).attr("y", &at).raw(">");
            out.text(&say::amount(value, series.unit)).raw("</text>");
        }
    }
    open_steps(room(len), out);
    let known = series
        .values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.map(|v| (i, v)));
    if series.line {
        out.raw(r#"<path class="ln" d=""#);
        let mut next = None;
        for (i, v) in known {
            if next == Some(i) {
                out.raw("V").number(y(v)).raw("h1");
            } else {
                out.raw("M").number(real(i)).raw(" ").number(y(v)).raw("h1");
            }
            next = Some(i + 1);
        }
        out.raw(r#""/>"#);
    } else {
        let gap = if size == Size::Low { 0.0 } else { 0.12 };
        // a zero that is known is drawn too
        let bar = |(i, v): (usize, f64), out: &mut Markup| {
            area(real(i) + gap, 1.0 - 2.0 * gap, y(v).min(99.0), 100.0, out);
        };
        let (open, over): (Vec<_>, Vec<_>) = known.partition(|(i, _)| series.open && i + 1 == len);
        for (class, bars) in [("", over), ("now", open)] {
            if size == Size::Tall {
                for (i, v) in bars {
                    let title = format!("{}: {}", series.at(i), say::amount(v, series.unit));
                    out.raw("<path").class(class).raw(r#" d=""#);
                    bar((i, v), out);
                    out.raw(r#""><title>"#).plain(&title).raw("</title></path>");
                }
            } else if !bars.is_empty() {
                out.raw("<path").class(class).raw(r#" d=""#);
                bars.into_iter().for_each(|one| bar(one, out));
                out.raw(r#""/>"#);
            }
        }
    }
    out.raw("</svg></svg>");
}

/// The height of a scale with all shares: 100 % and the room for its line.
const SHARES: f64 = 1.06;

/// At most four round values between `low` and `high`: 1, 2 or 5 times a power of ten apart.
fn scale(low: f64, high: f64) -> Vec<f64> {
    let power = 10_f64.powf((high - low).log10().floor());
    let steps = [0.1, 0.2, 0.5, 1.0, 2.0].map(|step| step * power);
    let step = steps
        .into_iter()
        .find(|step| (high - low) / step < 5.0)
        .unwrap_or(power);
    let first = (low / step).floor() + 1.0;
    let values = (0..5).map(|i| (first + f64::from(i)) * step);
    values.filter(|v| *v < low + 0.97 * (high - low)).collect()
}

/// The width of a letter of an axis, in hundredths of the narrowest drawing that has one.
const LETTER: f64 = 1.6;

/// The words under a drawing of `len` steps, each below its step. One that would stand out at the right ends there, and
/// one that has no room is left out.
pub(crate) fn axis(words: &[(usize, String)], len: usize, out: &mut Markup) {
    out.raw(r#"<svg class="axis" aria-hidden="true">"#);
    let mut end = 0.0;
    for (i, word) in words {
        let wide = LETTER * real(word.chars().count());
        let below = 100.0 * real(*i) / real(room(len));
        let at = below.min(100.0 - wide);
        if at < end {
            continue;
        }
        end = at + wide;
        out.raw(r#"<text y="12""#);
        if at < below {
            out.raw(r#" x="100%" text-anchor="end">"#);
        } else {
            out.attr("x", &format!("{at:.2}%")).raw(">");
        }
        out.text(word).raw("</text>");
    }
    out.raw("</svg>");
}

/// The classes of the parts of a whole, and of the steps of a grid: five, and no more.
pub(crate) const STEPS: [&str; 5] = ["g0", "g1", "g2", "g3", "g4"];

pub(crate) fn layers(layers: &Layers, out: &mut Markup) {
    let shares = layers.shares();
    out.raw(r#"<svg class="strip parts" role="img""#)
        .attr("aria-label", &layers.names.join(", "))
        .raw(">");
    let gaps = runs(shares.iter().map(Option::is_none)).into_iter();
    hatch(
        gaps.filter(|run| run.2).map(|run| (run.0, run.1)),
        room(shares.len()),
        out,
    );
    open_steps(room(shares.len()), out);
    for (part, class) in layers
        .names
        .iter()
        .enumerate()
        .map(|(i, _)| (i, STEPS.get(i).unwrap_or(&"g4")))
    {
        out.raw("<path").class(class).raw(r#" d=""#);
        for (i, parts) in shares.iter().enumerate() {
            let Some(parts) = parts else { continue };
            let below: f64 = parts.iter().take(part).sum();
            let share = parts.get(part).copied().unwrap_or(0.0);
            let bottom = 100.0 - 100.0 * below;
            area(real(i) + 0.06, 0.88, bottom - 100.0 * share, bottom, out);
        }
        out.raw(r#""/>"#);
    }
    out.raw("</svg></svg>");
}
