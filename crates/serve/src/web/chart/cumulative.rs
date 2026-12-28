//! A cumulative curve: how many things, the largest first, hold together how much of the whole.

use super::axis::{self, Tick};
use super::draw::{
    Across, Anchor, Drawing, FIELD, Mark, Part, Path, Pc, Px, Scale, Text, cut, width,
};
use super::hit::{Hit, Tip};
use super::lines::colour;
use super::stacked::PARTS;
use super::{Cell, Chart, Frame, Head, NO_NUMBER, both, figure, key, no_rows, single, table};
use crate::web::fmt;
use crate::web::html::Html;

/// The shares that have a mark (docs/spec/web.md#charts).
const MARKS: [(f64, &str); 3] = [(0.5, "50"), (0.9, "90"), (0.99, "99")];
/// Two ranks nearer than this part of the axis have one point: 6 px of a wide box, 2 px of a narrow one.
const NEAR: f64 = 1.0 / 120.0;

/// Things in the order of what they hold.
#[derive(Clone, Copy, Debug)]
pub struct Cover<'a> {
    /// "relays".
    pub things: &'a str,
    /// What they hold: "events of 2027-05".
    pub whole: &'a str,
    /// Two at most (docs/spec/web.md#charts).
    pub curves: &'a [Curve<'a>],
}

/// The first `rank` things together hold the share, 0 to 1.
#[derive(Clone, Copy, Debug)]
pub struct Curve<'a> {
    /// Told from the other curve by it: "notes".
    pub name: &'a str,
    /// In the order of the ranks, from 1 to all of the things.
    pub points: &'a [(u64, f64)],
}

/// Step lines on a log scale of the ranks: between two things nothing was measured, so no slope joins them. Their marks
/// say how many things hold 50 %, 90 % and 99 %.
pub fn cumulative(frame: &Frame<'_>, cover: &Cover<'_>) -> Chart {
    let Some(drawn) = Drawn::of(cover) else {
        return no_rows(frame);
    };
    let forms = [false, true].map(|narrow| {
        let above = Html::text(&format!("share of the {}", cover.whole));
        single(frame, above, draw(&drawn, narrow))
    });
    let below = Html::text(&format!("{}, the largest first · log scale", cover.things));
    let names = drawn.curves.iter().map(|curve| curve.name.clone());
    let parts = PARTS.iter().zip(names.filter(|_| drawn.many()));
    let key = key(
        frame,
        parts.map(|((_, form), name)| (*form, name)).collect(),
    );
    figure(key, both(frame, forms, &below), numbers(frame, &drawn))
}

/// The curves at the ranks that a box can show, which are the rows of the numbers too.
struct Drawn<'a> {
    things: &'a str,
    ranks: Vec<u64>,
    most: u64,
    curves: Vec<Steps>,
}

struct Steps {
    name: String,
    /// The share at each of the ranks: none before the first point.
    shares: Vec<Option<f64>>,
    /// The first rank at or over each share of `MARKS`, the share, and its digits. A rank has one mark, its highest.
    marks: Vec<(u64, f64, &'static str)>,
}

impl<'a> Drawn<'a> {
    fn of(cover: &Cover<'a>) -> Option<Drawn<'a>> {
        let clean = cover
            .curves
            .iter()
            .map(|curve| (curve, rising(curve.points)));
        let clean: Vec<(&Curve<'_>, Vec<(u64, f64)>)> =
            clean.filter(|(_, points)| !points.is_empty()).collect();
        let ends = clean.iter().filter_map(|(_, points)| points.last());
        let ends: Vec<u64> = ends.map(|(rank, _)| *rank).collect();
        let mut drawn = Drawn {
            things: cover.things,
            ranks: Vec::new(),
            most: *ends.iter().max()?,
            curves: Vec::new(),
        };
        let marks: Vec<_> = clean.iter().map(|(_, points)| marks(points)).collect();
        let marked = marks.iter().flatten().map(|(rank, ..)| *rank);
        let kept: Vec<u64> = marked.chain(ends).collect();
        let given = clean.iter().flat_map(|(_, points)| points);
        let mut given: Vec<u64> = given.map(|(rank, _)| *rank).collect();
        given.sort_unstable();
        given.dedup();
        let mut last = f64::MIN;
        for rank in given {
            let at = drawn.at(rank);
            if at - last >= NEAR || kept.contains(&rank) {
                drawn.ranks.push(rank);
                last = at;
            }
        }
        for ((curve, points), marks) in clean.into_iter().zip(marks) {
            let held = |rank: &u64| {
                let after = points.partition_point(|(at, _)| at <= rank);
                let (_, share) = points.get(after.checked_sub(1)?)?;
                Some(*share)
            };
            drawn.curves.push(Steps {
                name: fmt::visible(curve.name),
                shares: drawn.ranks.iter().map(held).collect(),
                marks,
            });
        }
        Some(drawn)
    }

    fn many(&self) -> bool {
        self.curves.len() > 1
    }

    /// The place of a rank on the axis.
    fn at(&self, rank: u64) -> f64 {
        if self.most <= 1 {
            return 0.0;
        }
        fmt::float(rank).log10() / fmt::float(self.most).log10()
    }
}

/// The points in the order of their ranks. A share never falls, and the sum of many shares may pass 1 by its last digit.
fn rising(given: &[(u64, f64)]) -> Vec<(u64, f64)> {
    let mut points: Vec<(u64, f64)> = Vec::new();
    for (rank, share) in given {
        let (before, held) = points.last().copied().unwrap_or((0, 0.0));
        if *rank > before && share.is_finite() {
            points.push((*rank, share.clamp(held, 1.0)));
        }
    }
    points
}

fn marks(points: &[(u64, f64)]) -> Vec<(u64, f64, &'static str)> {
    let mut marks: Vec<(u64, f64, &str)> = Vec::new();
    for (share, name) in MARKS {
        // the sum of many shares may miss its mark by the last digit
        let first = points.iter().find(|(_, held)| *held >= share - 1e-9);
        if let Some((rank, _)) = first {
            marks.retain(|(before, ..)| before != rank);
            marks.push((*rank, share, name));
        }
    }
    marks
}

fn numbers(frame: &Frame<'_>, drawn: &Drawn<'_>) -> Html {
    let mut head = vec![Head::Number(format!("First {}", drawn.things))];
    head.extend(drawn.curves.iter().map(|curve| {
        Head::Number(if drawn.many() {
            format!("{}, share together", curve.name)
        } else {
            "Share together".to_owned()
        })
    }));
    head.push(Head::Words("Mark".to_owned()));
    let rows = drawn.ranks.iter().enumerate().map(|(i, rank)| {
        let mut row = vec![Cell::Number(fmt::count(*rank))];
        let mut words = Vec::new();
        for curve in &drawn.curves {
            row.push(match curve.shares.get(i).copied().flatten() {
                Some(share) => Cell::Quantity(fmt::share(share)),
                None => Cell::Missing(NO_NUMBER),
            });
            if let Some((.., mark)) = curve.marks.iter().find(|(at, ..)| at == rank) {
                words.push(if drawn.many() {
                    format!("{} {mark} %", curve.name)
                } else {
                    format!("{mark} %")
                });
            }
        }
        row.push(Cell::Note(words.join("; ")));
        row
    });
    table(frame, head, rows.collect())
}

fn draw(drawn: &Drawn<'_>, narrow: bool) -> Drawing {
    // room over the plot for the words of the highest mark
    const TOP: f64 = 28.0;
    let scale = Scale::share(TOP, if narrow { 132.0 } else { 160.0 });
    let (class, right) = if narrow {
        ("ch-cum n", 8.0)
    } else {
        ("ch-cum", 16.0)
    };
    let mut drawing = Drawing::new(narrow, class, scale.room(), right);
    scale.grid(&mut drawing);
    let many = drawn.many();
    let paths = drawn.curves.iter().enumerate();
    let paths =
        paths.map(|(i, curve)| Path::line(format!("line {}", colour(i, many)), path(drawn, curve)));
    drawing.marks.push(Mark::Paths {
        y: Px(TOP),
        height: Px(scale.height),
        paths: paths.collect(),
    });
    for i in 0..drawn.curves.len() {
        write_marks(&mut drawing, &scale, drawn, i);
    }
    let ticks = ticks(drawn, drawing.plot());
    axis::draw(&mut drawing, ticks, scale.floor());
    drawing
}

/// From the floor up at the first rank, then a step at each rank, and level to the end of the axis.
fn path(drawn: &Drawn<'_>, curve: &Steps) -> String {
    let y = |share: f64| Px(FIELD - share * FIELD);
    let mut places = Vec::new();
    let mut held = 0.0;
    for (rank, share) in drawn.ranks.iter().zip(&curve.shares) {
        let Some(share) = *share else { continue };
        let x = Px(drawn.at(*rank) * FIELD);
        places.extend([format!("{x} {}", y(held)), format!("{x} {}", y(share))]);
        held = share;
    }
    places.push(format!("{FIELD} {}", y(held)));
    format!("M{}", places.join(" L"))
}

/// The marks of curve `i`: a dot on the line, a rule down to its rank, and its words where they find room.
fn write_marks(drawing: &mut Drawing, scale: &Scale, drawn: &Drawn<'_>, i: usize) {
    let many = drawn.many();
    let Some(curve) = drawn.curves.get(i) else {
        return;
    };
    for (rank, share, percent) in &curve.marks {
        let (at, y, count) = (drawn.at(*rank), scale.y(*share), fmt::count(*rank));
        let label = |longest: usize, things: bool| -> Vec<Part> {
            let name = match many {
                true => format!("{} ", cut(&curve.name, longest)),
                false => String::new(),
            };
            // "1 relays" is no phrase, and the words of the axis say what is counted
            let things = match rank {
                2.. if things => format!(" {}", drawn.things),
                _ => String::new(),
            };
            vec![
                ("word", name),
                ("val", count.clone()),
                ("word", format!("{things} · ")),
                ("val", (*percent).to_owned()),
                ("u", " %".to_owned()),
            ]
        };
        let things = if *rank > 1 { drawn.things } else { "" };
        let value = (
            format!("{count} {things}").trim_end().to_owned(),
            format!("{percent} %"),
        );
        let name = many.then(|| (curve.name.clone(), String::new()));
        let lines = name.into_iter().chain([value]).collect();
        let hit = Hit {
            x: Across::Pixels(Pc(at), Px(24.0), Anchor::Middle),
            y: Px(y - 12.0),
            height: Px(24.0),
            lit: None,
            tip: Tip::over(drawing, at, y - 6.0, 0.0, lines),
        };
        drawing.hits.push(hit);
        drawing.marks.extend([
            Mark::Vertical {
                x: Pc(at),
                y0: Px(y),
                y1: Px(scale.floor()),
                class: "lead",
            },
            Mark::Dot {
                x: Pc(at),
                y: Px(y),
                radius: Px(3.5),
                class: colour(i, many),
                is_ring: false,
            },
        ]);
        // under the line at the right of the mark, where the line is higher; else over it at the left; and never on the
        // side of the other curve
        let others = drawn.curves.iter().enumerate().filter(|(k, _)| *k != i);
        let place = drawn.ranks.iter().position(|kept| kept == rank);
        let others: Vec<f64> = others
            .filter_map(|(_, other)| *other.shares.get(place?)?)
            .collect();
        let under = others.iter().all(|other| other >= share);
        let over = others.iter().all(|other| other <= share);
        let sides = [
            (under, 8.0, 16.0, Anchor::Start),
            (over, -8.0, -8.0, Anchor::End),
        ];
        [(16, true), (16, false), (8, false)]
            .into_iter()
            .flat_map(|(longest, things)| sides.map(|side| (label(longest, things), side)))
            .any(|(parts, (clear, dx, dy, anchor))| {
                clear
                    && drawing.write_if_free(Text {
                        x: Pc(at),
                        dx: Px(dx),
                        y: Px(y + dy),
                        anchor,
                        class: "halo",
                        parts,
                    })
            });
    }
}

/// The powers of ten that leave the last rank its room, and the last rank.
fn ticks(drawn: &Drawn<'_>, plot: f64) -> Vec<Tick> {
    let tick = |rank: u64, last: bool| Tick {
        at: drawn.at(rank),
        label: fmt::count(rank),
        under: None,
        last,
    };
    let room = |rank: u64| width(&[("tick", fmt::count(rank))]);
    let powers = (0..16).map(|power| 10_u64.pow(power));
    powers
        .take_while(|rank| {
            let left = (1.0 - drawn.at(*rank)) * plot;
            *rank < drawn.most && left > room(*rank) / 2.0 + room(drawn.most) + 8.0
        })
        .map(|rank| tick(rank, false))
        .chain([tick(drawn.most, true)])
        .collect()
}
