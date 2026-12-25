//! The marks of a drawing and the rules of their geometry (design/study/tools/charts.py draws the same). The plot is
//! the content box of the SVG, its padding holds the labels, and `templates/chart-svg.html` writes each mark.

use std::fmt;

use askama::Template;

use super::axis::index;
use super::hit::Hit;
use super::{Frame, LOW};
use crate::web::html::Html;

/// The hatch is at least two strokes wide, so that it reads as a hatch.
pub(super) const HATCH_MIN: f64 = 10.0;
/// The same under a hatch: two whole steps of the pattern, whose lines move with a shifted mark, so that the two are one
/// hatch.
const HATCH_UNDER: f64 = 12.0;
/// The advance of a character at the text size of a chart, 12 px: the mono face has one, the text face at most this
/// for the words that a chart writes.
const MONO: f64 = 6.0;
const PROSE: f64 = 6.5;
/// The same for the name of a row, 13 px, in the mono face.
pub(super) const NAME: f64 = 7.0;
/// The side of the field in which a path gives its places: the plot stretches it to its own width and height.
pub(super) const FIELD: f64 = 1000.0;
/// The baseline of the words over the plot, above its top.
pub(super) const OVER: f64 = 9.0;

/// A fraction of the plot, written as a percent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pc(pub f64);

impl fmt::Display for Pc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", trimmed(self.0 * 100.0, 3))
    }
}

/// Pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Px(pub f64);

impl Px {
    pub(super) fn half(self) -> Px {
        Px(self.0 / 2.0)
    }
}

impl fmt::Display for Px {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&trimmed(self.0, 2))
    }
}

/// `v` with at most `places` decimals and no zero at their end.
pub(super) fn trimmed(v: f64, places: usize) -> String {
    let text = format!("{v:.places$}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

/// The width of a list of text parts, as an upper bound.
pub(super) fn width(parts: &[Part]) -> f64 {
    parts
        .iter()
        .map(|(class, text)| {
            let chars = u32::try_from(text.chars().count()).map_or(f64::MAX, f64::from);
            chars
                * match *class {
                    "val" | "tick" | "v" | "meth" => MONO,
                    "lab" => NAME,
                    _ => PROSE,
                }
        })
        .sum()
}

/// The next step of 4 px at or over `v`, and at most `most`: the paddings that the stylesheet has a class for.
fn padding(v: f64, most: f64) -> f64 {
    ((v / 4.0).ceil() * 4.0).min(most)
}

/// A piece of a text: its class and its characters.
pub(super) type Part = (&'static str, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Anchor {
    Start,
    Middle,
    End,
}

/// Where a rect stands along the plot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Across {
    /// From one fraction of the plot, as wide as another.
    Share(Pc, Pc),
    /// So many pixels that start, end, or have their middle at a fraction of the plot.
    Pixels(Pc, Px, Anchor),
}

/// A mark in pieces, one under the other: the class, the first pixel and the height of each. A drawing and its key take
/// it from one place.
pub(super) type Form = &'static [(&'static str, f64, f64)];

/// The hatch as a key draws it.
pub(super) const HATCH: Form = &[("hatchbox", 0.0, 14.0)];

pub(super) enum Mark {
    Horizontal {
        y: Px,
        class: &'static str,
    },
    Vertical {
        x: Pc,
        y0: Px,
        y1: Px,
        class: &'static str,
    },
    Rect {
        x: Across,
        y: Px,
        height: Px,
        class: &'static str,
    },
    Dot {
        x: Pc,
        y: Px,
        radius: Px,
        class: String,
    },
    /// The hatches of a drawing that has many, in one group, so that each writes only its place and its title.
    Hatches(Vec<Hatch>),
    /// Lines or areas in a field of `FIELD` by `FIELD` over the plot.
    Paths {
        y: Px,
        height: Px,
        paths: Vec<Path>,
    },
    Text(Text),
}

pub(super) struct Hatch {
    pub x: Across,
    pub y: Px,
    pub height: Px,
    pub title: String,
}

pub(super) struct Path {
    pub class: String,
    pub d: String,
    /// What each piece of it stands for, where it draws the marks of many periods in one element.
    pub title: &'static str,
}

impl Path {
    pub(super) fn line(class: String, d: String) -> Path {
        Path {
            class,
            d,
            title: "",
        }
    }
}

/// A box as a piece of a path: `from..to` along the plot and `top..floor` down it, in fractions.
pub(super) fn block((from, to): (f64, f64), (top, floor): (f64, f64)) -> String {
    let [from, to] = [from, to].map(|x| trimmed(x * FIELD, 1));
    let [top, floor] = [top, floor].map(|y| trimmed(y * FIELD, 1));
    format!("M{from} {floor}V{top}H{to}V{floor}Z")
}

/// Words at a place of the plot, moved by `dx`.
pub(super) struct Text {
    pub x: Pc,
    pub dx: Px,
    pub y: Px,
    pub anchor: Anchor,
    pub class: &'static str,
    pub parts: Vec<Part>,
}

/// One SVG of a chart.
pub(super) struct Drawing {
    /// The width of the smallest box that it stands in.
    pub smallest: f64,
    pub class: &'static str,
    /// The padding on the left and on the right: whole steps of 4 px.
    pub left: f64,
    pub right: f64,
    pub height: Px,
    pub marks: Vec<Mark>,
    /// The targets of the pointer, painted over every mark.
    pub hits: Vec<Hit>,
    /// The words of hatches that found no room in the drawing: the key says them.
    pub unnamed: Vec<&'static str>,
    /// What a letter of the y axis stands for: "M is a million".
    pub scale: &'static str,
    /// The boxes of the texts so far, for the smallest box of the form: left, right, top, bottom.
    taken: Vec<[f64; 4]>,
    /// The spans so far, from and to as fractions of the plot, in the smallest box.
    spans: Vec<(f64, f64)>,
}

/// The widest box of a drawing: the page.
const WIDEST: f64 = 1136.0;

impl Drawing {
    /// A form with room for labels of `left` and `right` pixels beside its plot. Its smallest box is 236 px, a column of a
    /// page at 320 px, or 720 px, from which on the stylesheet shows the wide form.
    pub(super) fn new(narrow: bool, class: &'static str, left: f64, right: f64) -> Drawing {
        // the room of every count below 2^53 (docs/spec/api.md#conventions) with three characters of a name
        let most = if narrow {
            (72.0, 160.0)
        } else {
            (320.0, 240.0)
        };
        Drawing {
            left: padding(left, most.0),
            right: padding(right, most.1),
            ..Drawing::bare(class, if narrow { 236.0 } else { 720.0 }, 0.0)
        }
    }

    /// A drawing of one height with nothing beside its plot, the same in every box from `smallest` pixels on.
    pub(super) fn bare(class: &'static str, smallest: f64, height: f64) -> Drawing {
        Drawing {
            smallest,
            class,
            left: 0.0,
            right: 0.0,
            height: Px(height),
            marks: Vec::new(),
            hits: Vec::new(),
            unnamed: Vec::new(),
            scale: "",
            taken: Vec::new(),
            spans: Vec::new(),
        }
    }

    /// The words over the drawing: what its axis counts, and what a tick with a letter means.
    pub(super) fn above(&self, unit: &str) -> Html {
        match self.scale {
            "" => Html::text(unit),
            letter => Html::text(&format!("{unit}; {letter}")),
        }
    }

    /// The width of the plot in the smallest box.
    pub(super) fn plot(&self) -> f64 {
        self.smallest - self.left - self.right
    }

    /// The SVG, named `what`, tied to the numbers of the chart. `id` is its own in the page.
    pub(super) fn svg(&self, frame: &Frame<'_>, id: &str, what: &str) -> Html {
        self.drawn(Some(frame.id), (id, true), what)
    }

    /// The SVG, with the numbers that the page has of it. `hatch`: the name of the pattern of its hatches, and whether it
    /// brings the pattern: the drawings of a list share one.
    pub(super) fn drawn(&self, numbers: Option<&str>, hatch: (&str, bool), what: &str) -> Html {
        #[derive(Template)]
        #[template(path = "chart-svg.html")]
        struct Svg<'a> {
            numbers: Option<&'a str>,
            hatch: (&'a str, bool),
            what: &'a str,
            drawing: &'a Drawing,
        }
        Html::of(&Svg {
            numbers,
            hatch,
            what,
            drawing: self,
        })
    }

    /// The box of a text in the smallest box of the form: left, right, top, bottom.
    fn place(&self, text: &Text) -> [f64; 4] {
        let w = width(&text.parts);
        let at = text.x.0 * self.plot() + text.dx.0;
        let left = match text.anchor {
            Anchor::Start => at,
            Anchor::Middle => at - w / 2.0,
            Anchor::End => at - w,
        };
        [left, left + w, text.y.0 - 11.0, text.y.0 + 3.0]
    }

    pub(super) fn write(&mut self, text: Text) {
        self.taken.push(self.place(&text));
        self.marks.push(Mark::Text(text));
    }

    /// Writes a text that meets no other one and stays in the figure; else gives false.
    pub(super) fn write_if_free(&mut self, text: Text) -> bool {
        let [l, r, t, b] = self.place(&text);
        let meets = self
            .taken
            .iter()
            .any(|[l0, r0, t0, b0]| l < r0 + 4.0 && *l0 < r + 4.0 && t < *b0 && *t0 < b);
        let free = !meets && l >= -self.left && r <= self.plot() + self.right;
        if free {
            self.write(text);
        }
        free
    }

    /// Writes over or under a mark at `x`: in the middle of it, else on the side that keeps the words in the figure.
    pub(super) fn beside(&mut self, x: Pc, y: f64, class: &'static str, parts: &[Part]) -> bool {
        [Anchor::Middle, Anchor::Start, Anchor::End]
            .into_iter()
            .any(|anchor| {
                self.write_if_free(Text {
                    x,
                    dx: Px(0.0),
                    y: Px(y),
                    anchor,
                    class,
                    parts: parts.to_vec(),
                })
            })
    }

    /// `least` pixels in place of `from..to` (fractions of the plot), where the smallest box gives it fewer: around its
    /// middle, or where that leaves the plot, from the first of `edges` on or up to the last.
    fn widened(&self, (from, to): (f64, f64), least: f64, edges: (f64, f64)) -> Option<Across> {
        let (plot, middle) = (self.plot(), f64::midpoint(from, to));
        let (at, anchor) = match middle * plot {
            _ if (to - from) * plot >= least => return None,
            x if x < least / 2.0 => (edges.0, Anchor::Start),
            x if x > plot - least / 2.0 => (edges.1, Anchor::End),
            _ => (middle, Anchor::Middle),
        };
        Some(Across::Pixels(Pc(at), Px(least), anchor))
    }

    /// A span of time in its form, `least` pixels wide at least in every box: where a box may give it fewer, the pixels
    /// lie under the span itself. Over another span it stands on the ground of the page from `top` on, so that one does not
    /// show through it.
    pub(super) fn span(
        &mut self,
        (from, to): (f64, f64),
        least: f64,
        (top, height): (f64, f64),
        form: &[(&'static str, f64, f64)],
    ) {
        let own = Across::Share(Pc(from), Pc(to - from));
        let under = self.widened((from, to), least, (0.0, 1.0));
        // no box shows the own width of a span that is under `least` in the widest one
        let is_shown = under.is_none() || (to - from) * WIDEST > least;
        let more = under.as_ref().map_or(0.0, |_| least / self.plot());
        let place = (from - more, to + more);
        let is_over = |other: &(f64, f64)| place.0 < other.1 && other.0 < place.1;
        let plate = self.spans.iter().any(is_over).then_some("plate");
        self.spans.push(place);
        for x in under.into_iter().chain(is_shown.then_some(own)) {
            self.marks.extend(plate.map(|class| Mark::Rect {
                x,
                y: Px(top),
                height: Px(height),
                class,
            }));
            for (class, y, height) in form {
                self.marks.push(Mark::Rect {
                    x,
                    y: Px(*y),
                    height: Px(*height),
                    class,
                });
            }
        }
    }

    /// The hatch over `from..to` (fractions of the plot) of a drawing with one form for boxes of many widths: it covers
    /// them in each box, and where the smallest box gives it fewer than `HATCH_UNDER` pixels, these lie under it.
    pub(super) fn hatch(
        &self,
        (from, to): (f64, f64),
        (top, height): (f64, f64),
        title: String,
    ) -> impl Iterator<Item = Hatch> + use<> {
        let hatch = move |x, title| Hatch {
            x,
            y: Px(top),
            height: Px(height),
            title,
        };
        let under = self.widened((from, to), HATCH_UNDER, (from, to));
        let under = under.map(|x| hatch(x, String::new()));
        let own = hatch(Across::Share(Pc(from), Pc(to - from)), title);
        under.into_iter().chain([own])
    }

    /// The hatched band of the periods `from..to` (fractions of the plot) that have no value, over the whole height,
    /// with its words over it.
    pub(super) fn gap(
        &mut self,
        (from, to): (f64, f64),
        top: f64,
        height: f64,
        words: &'static str,
    ) {
        let x = self
            .widened((from, to), HATCH_MIN, (0.0, 1.0))
            .unwrap_or(Across::Share(Pc(from), Pc(to - from)));
        self.marks.push(Mark::Rect {
            x,
            y: Px(top),
            height: Px(height),
            class: "hatchbox",
        });
        self.name_gap((from, to), top, words);
    }

    /// The words of a gap over its hatch, where the drawing has room for them there; else the key has them.
    pub(super) fn name_gap(&mut self, (from, to): (f64, f64), top: f64, words: &'static str) {
        let middle = Pc(f64::midpoint(from, to));
        if top > OVER && self.beside(middle, top - OVER, "note", &[("", words.to_owned())]) {
            self.marks.push(Mark::Vertical {
                x: middle,
                y0: Px(top - 4.0),
                y1: Px(top),
                class: "axis",
            });
        } else {
            self.unnamed.push(words);
        }
    }

    /// A value of a period with low coverage: the hatch with the height of the value, named in the key.
    pub(super) fn low(&mut self, x: Across, scale: &Scale, value: f64) {
        self.unnamed.push(LOW);
        let height = scale.height_of(value);
        self.marks.push(Mark::Rect {
            x,
            y: Px(scale.floor() - height),
            height: Px(height),
            class: "hatchbox lowbar",
        });
    }
}

/// The y axis: from 0, linear.
#[derive(Clone, Copy, Debug)]
pub(super) struct Scale {
    pub top: f64,
    step: f64,
    /// The unit of the ticks, what stands beside them, and the words for it.
    unit: (f64, &'static str, &'static str),
    /// The plot: its first pixel and its height.
    y: f64,
    pub height: f64,
}

impl Scale {
    /// The lowest round top over the largest of `values` with about `steps` steps between 0 and it. A scale of whole
    /// counts has whole steps.
    pub(super) fn over(
        values: impl Iterator<Item = f64>,
        steps: f64,
        y: f64,
        height: f64,
    ) -> Scale {
        let (most, whole) = values.fold((0.0, true), |(most, whole), v| {
            (v.max(most), whole && v.fract() == 0.0)
        });
        let (top, step) = round_top(most * 1.04, whole, steps);
        let unit = match top {
            t if t >= 1e13 => (1e12, "T", "T is a trillion"),
            t if t >= 1e10 => (1e9, "B", "B is a billion"),
            t if t >= 1e6 => (1e6, "M", "M is a million"),
            t if t >= 3e3 => (1e3, "k", "k is a thousand"),
            _ => (1.0, "", ""),
        };
        Scale {
            top,
            step,
            unit,
            y,
            height,
        }
    }

    /// The scale of a share, 0 to 100 %.
    pub(super) fn share(y: f64, height: f64) -> Scale {
        Scale {
            top: 1.0,
            step: 0.25,
            unit: (0.01, "%", ""),
            y,
            height,
        }
    }

    /// The scale of a small chart, whose highest value fills it: it has no ticks, and its words say the value.
    pub(super) fn to(most: f64, y: f64, height: f64) -> Scale {
        let top = if most > 0.0 { most } else { 1.0 };
        Scale {
            top,
            step: top,
            unit: (1.0, "", ""),
            y,
            height,
        }
    }

    pub(super) fn y(&self, value: f64) -> f64 {
        self.y + self.height - value / self.top * self.height
    }

    /// The height of a column. A count that is not zero is never drawn as nothing.
    pub(super) fn height_of(&self, value: f64) -> f64 {
        if value == 0.0 {
            0.0
        } else {
            (self.floor() - self.y(value)).max(1.0)
        }
    }

    pub(super) fn floor(&self) -> f64 {
        self.y + self.height
    }

    /// The value of a tick, and what stands beside it: thousands as k, millions as M.
    fn tick(&self, value: f64) -> Vec<Part> {
        let (unit, letter, _) = self.unit;
        let mut parts = vec![("tick", super::number(value / unit))];
        if value > 0.0 && !letter.is_empty() {
            parts.push(("u", format!(" {letter}")));
        }
        parts
    }

    pub(super) fn words(&self) -> &'static str {
        self.unit.2
    }

    fn ticks(&self) -> impl Iterator<Item = f64> + '_ {
        (0_u8..=12)
            .map(|i| f64::from(i) * self.step)
            .take_while(|v| *v < self.top + self.step / 2.0)
    }

    /// The room that the labels of the ticks need.
    pub(super) fn room(&self) -> f64 {
        self.ticks()
            .map(|v| width(&self.tick(v)) + 12.0)
            .fold(0.0, f64::max)
    }

    /// The grid and its labels.
    pub(super) fn grid(&self, drawing: &mut Drawing) {
        for v in self.ticks() {
            let y = self.y(v).floor() + 0.5;
            let class = if v == 0.0 { "axis" } else { "grid" };
            drawing.marks.push(Mark::Horizontal { y: Px(y), class });
            drawing.write(Text {
                x: Pc(0.0),
                dx: Px(-8.0),
                y: Px(y + 4.0),
                anchor: Anchor::End,
                class: "tick",
                parts: self.tick(v),
            });
        }
    }
}

fn round_top(v: f64, whole: bool, steps: f64) -> (f64, f64) {
    if v <= 0.0 {
        return (1.0, 1.0);
    }
    let exponent = v.log10().floor();
    let mut best: Option<(f64, f64, f64)> = None;
    for e in -2..2 {
        for m in [1.0, 2.0, 2.5, 4.0, 5.0] {
            let step = m * 10_f64.powf(exponent + f64::from(e));
            let n = (v / step - 1e-9).ceil();
            if n < (steps - 1.0).max(2.0) || n > steps + 1.0 || (whole && step.fract() != 0.0) {
                continue;
            }
            let round = (n * step, (n - steps).abs(), step);
            if best.is_none_or(|(top, off, _)| (round.0, round.1) < (top, off)) {
                best = Some(round);
            }
        }
    }
    best.map_or((v.ceil(), 1.0), |(top, _, step)| (top, step))
}

/// Label places moved apart, in their order, until each is `gap` from the next, between `least` and `most`.
pub(super) fn spread(places: &[f64], gap: f64, least: f64, most: f64) -> Vec<f64> {
    let mut order: Vec<usize> = (0..places.len()).collect();
    let at = |i: &usize| places.get(*i).copied().unwrap_or_default();
    order.sort_by(|a, b| at(a).total_cmp(&at(b)));
    let mut moved: Vec<f64> = order.iter().map(at).collect();
    let down = |moved: &mut Vec<f64>, start: f64| {
        let mut free = start;
        for place in moved.iter_mut() {
            *place = place.max(free);
            free = *place + gap;
        }
    };
    down(&mut moved, f64::MIN);
    let mut free = most;
    for place in moved.iter_mut().rev() {
        *place = place.min(free);
        free = *place - gap;
    }
    down(&mut moved, least);
    let mut out = places.to_vec();
    for (i, place) in order.into_iter().zip(moved) {
        if let Some(slot) = out.get_mut(i) {
            *slot = place;
        }
    }
    out
}

/// `whole` shared out by the values of its parts, each with the least that it needs to be seen. A part that is not zero
/// has its least, taken from the parts that have more; where `whole` has no room for that, no part has more than an even
/// share of it for its least.
pub(super) fn portions(parts: &[(f64, f64)], whole: f64) -> Vec<f64> {
    let some = parts.iter().filter(|(value, _)| *value > 0.0).count();
    let even = whole / index(some.max(1));
    let mut held = vec![false; parts.len()];
    loop {
        let sum = |which: bool, of: fn(&(f64, f64)) -> f64| -> f64 {
            let all = parts.iter().zip(&held);
            all.filter(|(_, held)| **held == which)
                .map(|(part, _)| of(part).min(if which { even } else { f64::MAX }))
                .sum()
        };
        let rest = whole - sum(true, |(_, least)| *least);
        let free = sum(false, |(value, _)| *value);
        let shares: Vec<f64> = parts
            .iter()
            .zip(&held)
            .map(|((value, least), held)| match value {
                v if *v <= 0.0 => 0.0,
                _ if *held => least.min(even),
                v => v / free * rest,
            })
            .collect();
        let mut settled = true;
        for ((held, share), (value, least)) in held.iter_mut().zip(&shares).zip(parts) {
            if *value > 0.0 && !*held && *share < least.min(even) {
                *held = true;
                settled = false;
            }
        }
        if settled {
            return shares;
        }
    }
}

/// `name` with at most `longest` characters: the end is cut, and `…` says so. The title and the numbers have it whole.
pub(super) fn cut(name: &str, longest: usize) -> String {
    if name.chars().count() <= longest {
        return name.to_owned();
    }
    let kept = name.chars().take(longest.saturating_sub(1));
    kept.chain(['…']).collect()
}
