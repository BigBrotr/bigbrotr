//! The marks of a drawing and the rules of their geometry (design/study/tools/charts.py draws the same). The plot is
//! the content box of the SVG, its padding holds the labels, and `templates/chart.html` writes each mark.

use std::fmt;

use super::LOW;

/// The hatch is at least two strokes wide, so that it reads as a hatch.
const HATCH_MIN: f64 = 10.0;
/// The advance of a character at the text size of a chart, 12 px: the mono face has one, the text face at most this
/// for the words that a chart writes.
const MONO: f64 = 6.0;
const PROSE: f64 = 6.5;
/// The side of the field in which a path gives its places: the plot stretches it to its own width and height.
pub(super) const FIELD: f64 = 1000.0;
/// The baseline of the words over the plot, above its top.
pub(super) const OVER: f64 = 9.0;

/// A fraction of the plot, written as a percent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pc(pub f64);

impl fmt::Display for Pc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", trimmed(self.0 * 100.0, 4))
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
                * if matches!(*class, "val" | "tick" | "v" | "meth") {
                    MONO
                } else {
                    PROSE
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

/// The end of the box in which a rect stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Across {
    /// From one fraction of the plot, as wide as another.
    Share(Pc, Pc),
    /// So many pixels around a fraction of the plot.
    Around(Pc, Px),
}

pub(super) enum Mark {
    Horizontal {
        y: Px,
        class: &'static str,
    },
    Vertical {
        x: Pc,
        y0: Px,
        y1: Px,
    },
    Rect {
        x: Across,
        y: Px,
        height: Px,
        class: &'static str,
        title: String,
    },
    Dot {
        x: Pc,
        y: Px,
        class: String,
        title: String,
    },
    /// Lines in a field of `FIELD` by `FIELD` over the plot: a class and a path each.
    Lines {
        y: Px,
        height: Px,
        paths: Vec<(String, String)>,
    },
    Text(Text),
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

/// One form of a chart.
pub(super) struct Drawing {
    pub narrow: bool,
    pub class: &'static str,
    /// The padding on the left and on the right: whole steps of 4 px.
    pub left: f64,
    pub right: f64,
    pub height: Px,
    pub marks: Vec<Mark>,
    /// The words of hatches that found no room in the drawing.
    pub unnamed: Vec<&'static str>,
    /// What a letter of the y axis stands for: "M is a million".
    pub scale: &'static str,
    /// The boxes of the texts so far, for the smallest box of the form: left, right, top, bottom.
    taken: Vec<[f64; 4]>,
}

impl Drawing {
    /// A form with room for labels of `left` and `right` pixels beside its plot.
    pub(super) fn new(narrow: bool, class: &'static str, left: f64, right: f64) -> Drawing {
        // the room of every count below 2^53 (docs/spec/api.md#conventions) with three characters of a name
        let most = if narrow {
            (72.0, 160.0)
        } else {
            (320.0, 240.0)
        };
        Drawing {
            narrow,
            class,
            left: padding(left, most.0),
            right: padding(right, most.1),
            height: Px(0.0),
            marks: Vec::new(),
            unnamed: Vec::new(),
            scale: "",
            taken: Vec::new(),
        }
    }

    /// The width of the plot in the smallest box of the form: 236 px, a column of a page at 320 px, or 720 px, from
    /// which on the stylesheet shows the wide form.
    pub(super) fn plot(&self) -> f64 {
        (if self.narrow { 236.0 } else { 720.0 }) - self.left - self.right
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
    fn write_if_free(&mut self, text: Text) -> bool {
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

    /// The hatched band of the periods `from..to` (fractions of the plot) that have no value, over the whole height,
    /// with its words over it.
    pub(super) fn gap(
        &mut self,
        (from, to): (f64, f64),
        top: f64,
        height: f64,
        words: &'static str,
        title: String,
    ) {
        let middle = Pc(f64::midpoint(from, to));
        let x = if (to - from) * self.plot() < HATCH_MIN {
            Across::Around(middle, Px(HATCH_MIN))
        } else {
            Across::Share(Pc(from), Pc(to - from))
        };
        self.marks.push(Mark::Rect {
            x,
            y: Px(top),
            height: Px(height),
            class: "hatchbox",
            title,
        });
        if self.beside(middle, top - OVER, "note", &[("", words.to_owned())]) {
            self.marks.push(Mark::Vertical {
                x: middle,
                y0: Px(top - 4.0),
                y1: Px(top),
            });
        } else {
            self.unnamed.push(words);
        }
    }

    /// A value of a period with low coverage: the hatch with the height of the value, named in the key.
    pub(super) fn low(&mut self, x: Across, scale: &Scale, value: f64, title: String) {
        self.unnamed.push(LOW);
        self.marks.push(Mark::Rect {
            x,
            y: Px(scale.y(value)),
            height: Px(scale.floor() - scale.y(value)),
            class: "hatchbox",
            title,
        });
    }
}

/// The y axis: from 0, linear.
#[derive(Clone, Copy, Debug)]
pub(super) struct Scale {
    pub top: f64,
    step: f64,
    /// The plot: its first pixel and its height.
    y: f64,
    pub height: f64,
}

impl Scale {
    /// The lowest round top over `most` with about `steps` steps between 0 and it. A scale of whole counts has whole
    /// steps.
    pub(super) fn over(most: f64, whole: bool, steps: f64, y: f64, height: f64) -> Scale {
        let (top, step) = round_top(most * 1.04, whole, steps);
        Scale {
            top,
            step,
            y,
            height,
        }
    }

    pub(super) fn y(&self, value: f64) -> f64 {
        self.y + self.height - value / self.top * self.height
    }

    pub(super) fn floor(&self) -> f64 {
        self.y + self.height
    }

    /// The value of a tick, and what stands beside it: thousands as k, millions as M.
    fn tick(&self, value: f64) -> Vec<Part> {
        let (unit, letter, _) = self.letter();
        let mut parts = vec![("tick", super::number(value / unit))];
        if value > 0.0 && !letter.is_empty() {
            parts.push(("u", format!(" {letter}")));
        }
        parts
    }

    /// The unit of the ticks, its letter, and the words for it.
    fn letter(&self) -> (f64, &'static str, &'static str) {
        match self.top {
            t if t >= 1e13 => (1e12, "T", "T is a trillion"),
            t if t >= 1e10 => (1e9, "B", "B is a billion"),
            t if t >= 1e6 => (1e6, "M", "M is a million"),
            t if t >= 3e3 => (1e3, "k", "k is a thousand"),
            _ => (1.0, "", ""),
        }
    }

    pub(super) fn words(&self) -> &'static str {
        self.letter().2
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
