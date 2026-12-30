//! How fast events spread: for each number of relays, the time in which half of the events and 95 % of them had come from
//! all of these relays, on a log axis from the first arrival.

use super::axis::{self, Tick, index};
use super::draw::{Across, Anchor, Drawing, Mark, Part, Pc, Px, Text, width};
use super::{Cell, Chart, DOT, Form, Frame, Head, RING, both, figure, key, no_rows, single, table};
use crate::web::fmt;
use crate::web::html::Html;

/// The events that came from one number of relays.
#[derive(Clone, Debug)]
pub struct Spread {
    /// The number of relays: "3 to 4".
    pub relays: &'static str,
    pub events: u64,
    /// The time of half of them, of 95 % and of all: its milliseconds and how the numbers say it.
    pub within: [(u64, Html); 3],
}

/// A row for each number of relays, with a full mark at the time of half of its events and a ring at that of 95 %.
pub fn spread(frame: &Frame<'_>, rows: &[Spread]) -> Chart {
    if rows.is_empty() {
        return no_rows(frame);
    }
    let forms = [false, true].map(|narrow| {
        let above = Html::text("events that came live, by the number of relays that sent them");
        single(frame, above, draw(rows, narrow))
    });
    let below = Html::text("time from the first relay to the last one\u{a0}· log scale");
    let words: Vec<(Form, String)> = vec![
        (DOT, "half of the events".to_owned()),
        (RING, "95 % of them".to_owned()),
    ];
    figure(
        key(frame, words),
        both(frame, forms, &below),
        numbers(frame, rows),
    )
}

/// The axis: `log10(1 + ms)`, which has a place for 0.
struct Log {
    /// The names that have room, and the end.
    ticks: Vec<Tick>,
    end: f64,
}

impl Log {
    /// Up to the first tick over `most_ms`, for a plot of `plot` pixels.
    fn over(most_ms: u64, plot: f64) -> Log {
        /// The room of a name with the space beside it.
        const ROOM: f64 = 48.0;
        const TICKS: [(u32, &str); 9] = [
            (10, "10 ms"),
            (100, "100 ms"),
            (1_000, "1 s"),
            (10_000, "10 s"),
            (60_000, "1 min"),
            (600_000, "10 min"),
            (3_600_000, "1 h"),
            (86_400_000, "1 d"),
            (604_800_000, "7 d"),
        ];
        let last = TICKS.iter().position(|(ms, _)| u64::from(*ms) >= most_ms);
        let shown = TICKS
            .get(..=last.unwrap_or(TICKS.len() - 1))
            .unwrap_or(&TICKS);
        let end = shown.last().map_or(1.0, |(ms, _)| f64::from(*ms));
        let mut axis = Log {
            ticks: Vec::new(),
            end,
        };
        // from the end on, so that it keeps its name
        let mut free = f64::INFINITY;
        for (ms, name) in shown.iter().rev() {
            let at = axis.at(f64::from(*ms));
            if at * plot + ROOM <= free || free.is_infinite() {
                free = at * plot;
                axis.ticks.push(Tick {
                    at,
                    label: (*name).to_owned(),
                    under: None,
                    last: false,
                });
            }
        }
        axis
    }

    fn at(&self, ms: f64) -> f64 {
        ((1.0 + ms).log10() / (1.0 + self.end).log10()).min(1.0)
    }
}

/// The time in one unit, `≈5 h` where it is not a whole one: the mark has the exact place, and the numbers have every digit.
fn about(ms: u64) -> [Part; 2] {
    let (unit, name) = match ms {
        0..1_000 => (1, "ms"),
        1_000..60_000 => (1_000, "s"),
        60_000..3_600_000 => (60_000, "min"),
        3_600_000..86_400_000 => (3_600_000, "h"),
        _ => (86_400_000, "d"),
    };
    let n = fmt::count((ms + unit / 2) / unit);
    let sign = if ms.is_multiple_of(unit) { "" } else { "≈" };
    [("val", format!("{sign}{n}")), ("u", format!(" {name}"))]
}

fn draw(rows: &[Spread], narrow: bool) -> Drawing {
    let label = |row: &Spread| -> Vec<Part> {
        let [(half, _), (most, _), _] = &row.within;
        let [half, most] = [*half, *most].map(about);
        let mut parts = vec![("word", "half ".to_owned())];
        parts.extend(half);
        parts.push(("word", ", 95 % ".to_owned()));
        parts.extend(most);
        parts
    };
    let name = |row: &Spread| vec![("word ink", format!("{} relays", row.relays))];
    let widest = |of: &dyn Fn(&Spread) -> Vec<Part>| {
        rows.iter().map(|row| width(&of(row))).fold(0.0, f64::max)
    };
    // wide: the name and the times stand beside the track; narrow: over it
    let mut drawing = if narrow {
        Drawing::new(true, "ch-arrival n", 8.0, 8.0)
    } else {
        Drawing::new(
            false,
            "ch-arrival",
            widest(&name) + 16.0,
            widest(&label) + 16.0,
        )
    };
    let (top, height) = if narrow { (4.0, 40.0) } else { (6.0, 30.0) };
    let base = top + height * index(rows.len()) + 4.0;
    let most = rows.iter().map(|row| row.within[1].0).max().unwrap_or(0);
    let log = Log::over(most, drawing.plot());
    if !narrow {
        // a rule of the grid crosses the tracks only: in a narrow box it would cross the names
        for tick in &log.ticks {
            drawing.marks.push(Mark::Vertical {
                x: Pc(tick.at),
                y0: Px(top),
                y1: Px(base),
                class: "grid",
            });
        }
    }
    for (i, row) in rows.iter().enumerate() {
        let y = top + height * index(i);
        let (words, track) = if narrow {
            (y + 13.0, y + 27.0)
        } else {
            (y + height / 2.0 + 4.5, y + height / 2.0)
        };
        for (at, dx, anchor, parts) in [
            (0.0, -drawing.left, Anchor::Start, name(row)),
            (1.0, drawing.right, Anchor::End, label(row)),
        ] {
            drawing.write(Text {
                x: Pc(at),
                dx: Px(dx),
                y: Px(words),
                anchor,
                class: "",
                parts,
            });
        }
        let [(half, _), (most, _), _] = &row.within;
        let [half, most] = [*half, *most].map(|ms| log.at(fmt::float(ms)));
        drawing.marks.extend([
            Mark::Horizontal {
                y: Px(track + 0.5),
                class: "track",
            },
            Mark::Rect {
                x: Across::Share(Pc(0.0), Pc(most)),
                y: Px(track),
                height: Px(1.0),
                class: "lead-r",
            },
        ]);
        // the ring first: where the two times are one, the full mark stands in it
        for (x, radius, is_ring) in [(most, 6.0, true), (half, 4.0, false)] {
            drawing.marks.push(Mark::Dot {
                x: Pc(x),
                y: Px(track + 0.5),
                radius: Px(radius),
                class: "c-ink".to_owned(),
                is_ring,
            });
        }
    }
    drawing.marks.push(Mark::Horizontal {
        y: Px(base + 0.5),
        class: "axis",
    });
    axis::draw(&mut drawing, log.ticks, base);
    drawing
}

fn numbers(frame: &Frame<'_>, rows: &[Spread]) -> Html {
    let numbers = ["Events", "Half within", "95 % within", "All within"];
    let head = std::iter::once(Head::Words("Live from".to_owned()))
        .chain(numbers.map(|name| Head::Number(name.to_owned())));
    let rows = rows.iter().map(|row| {
        let first = [
            Cell::Text(format!("{} relays", row.relays)),
            Cell::Number(fmt::count(row.events)),
        ];
        let within = row
            .within
            .iter()
            .map(|(_, said)| Cell::Quantity(said.clone()));
        first.into_iter().chain(within).collect()
    });
    table(frame, head.collect(), rows.collect())
}
