//! The timeline of an event: when each relay first gave it live, as a time after `created_at` on a log axis.

use std::collections::BTreeSet;

use bigbrotr_core::Method;

use super::axis::{self, Tick, index};
use super::draw::{
    Across, Anchor, Drawing, FIELD, Mark, NAME, Part, Path, Pc, Px, Text, cut, width,
};
use super::{Cell, Chart, Frame, Head, both, figure, message, no_rows, single, table};
use crate::web::blocks::{First, more_in};
use crate::web::fmt::{self, To};
use crate::web::html::Html;

/// So many sightings have a row each, and the marks of the later ones share the last row.
const ROWS: usize = 10;
/// The places of a mark on the shared row: two marks on one place are one.
const PLACES: f64 = 250.0;

/// The first sighting of an event on one relay by one method (docs/spec/api.md#res-event-relays).
#[derive(Clone, Debug)]
pub struct Arrival<'a> {
    pub relay: &'a str,
    /// The presence word of the relay: `served`.
    pub presence: &'static str,
    pub method: Method,
    /// The method, and `auth` for a session behind a login (`fmt::way`).
    pub way: String,
    pub first_seen_ms: i64,
    /// First seen minus `created_at`: only for a live sighting.
    pub delay_ms: Option<i64>,
}

/// The sightings of the event that the page does not have.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rest<'a> {
    /// The page did not read them all, so nobody counted them.
    pub is_unread: bool,
    /// The document that has every one.
    pub json: Option<&'a str>,
}

/// One mark for each live sighting. A history sighting has no mark: its time says when this installation asked, not
/// when the event came, and the numbers say how it was found.
pub fn timeline(
    frame: &Frame<'_>,
    created_at: u64,
    sightings: &[Arrival<'_>],
    rest: Rest<'_>,
) -> Chart {
    if sightings.is_empty() {
        return no_rows(frame);
    }
    let live: Vec<(&Arrival<'_>, i64)> = sightings
        .iter()
        .filter(|s| s.method == Method::Live)
        .filter_map(|s| Some((s, s.delay_ms?)))
        .collect();
    let body = if live.is_empty() {
        message(
            "No live sighting to draw.",
            "The time of a history sighting says when this installation asked, not when the event came.",
        )
    } else {
        let forms = [false, true].map(|narrow| {
            let above = Html::text(
                "live sightings; under 2 s is one value: the date of an event has whole seconds",
            );
            single(frame, above, draw(&live, rest.is_unread, narrow))
        });
        both(frame, forms, &below(created_at))
    };
    let shown = First::of(sightings.iter(), ROWS, |s| s.relay.len());
    let things = ["sighting", "sightings"];
    let more = more_in(shown.more, rest.is_unread, &things, rest.json);
    #[derive(askama::Template)]
    #[template(source = "{{ table }}{{ more }}", ext = "html")]
    struct Numbered {
        table: Html,
        more: Html,
    }
    let table = numbers(frame, &shown);
    figure(Html::default(), body, Html::of(&Numbered { table, more }))
}

fn below(created_at: u64) -> Html {
    #[derive(askama::Template)]
    #[template(
        source = r#"time after the date of the event, {{ at }}&nbsp;· log scale"#,
        ext = "html"
    )]
    struct Below {
        at: Html,
    }
    Html::of(&Below {
        at: fmt::created_at(created_at),
    })
}

/// The axis: `log10(1 + t / 0.1 s)`, which has a place for 0.
struct Log {
    ticks: Vec<(f64, &'static str)>,
    end: f64,
}

impl Log {
    /// The four ticks of docs/spec/web.md#event; a later one ends the axis when a sighting is later than a day.
    fn over(most_ms: i64) -> Log {
        const DAY: f64 = 86_400.0;
        let mut ticks = vec![
            (1.0, "1 s"),
            (60.0, "1 min"),
            (3_600.0, "1 h"),
            (DAY, "1 d"),
        ];
        let later = [
            (30.0 * DAY, "30 d"),
            (365.0 * DAY, "1 y"),
            (3_650.0 * DAY, "10 y"),
            (36_500.0 * DAY, "100 y"),
        ];
        let most = seconds(most_ms);
        if most > DAY {
            let end = later.iter().find(|(s, _)| *s >= most);
            ticks.extend(end.or(later.last()));
        }
        let end = ticks.last().map_or(DAY, |(s, _)| *s);
        Log { ticks, end }
    }

    fn at(&self, s: f64) -> f64 {
        let log = |s: f64| (1.0 + s / 0.1).log10();
        (log(s) / log(self.end)).min(1.0)
    }

    /// Everything under 2 s has the place of 1 s, the middle of what it can be; an event dated later than its arrival
    /// stands at the start.
    fn place(&self, delay_ms: i64) -> f64 {
        match delay_ms {
            ..=-2_000 => 0.0,
            -1_999..=1_999 => self.at(1.0),
            ms => self.at(seconds(ms)),
        }
    }
}

fn seconds(ms: i64) -> f64 {
    fmt::float(u64::try_from(ms).unwrap_or(0)) / 1000.0
}

/// The parts of a delay in a drawing: the digits in the mono face, the units in the text face.
fn figures(delay_ms: i64) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    for (value, unit) in fmt::delay(delay_ms) {
        let before = if parts.is_empty() { "" } else { " " };
        parts.push(("val", format!("{before}{value}")));
        parts.push(("u", format!(" {unit}")));
    }
    parts
}

fn draw(live: &[(&Arrival<'_>, i64)], is_unread: bool, narrow: bool) -> Drawing {
    // one sighting more needs no shared row
    let own = if live.len() > ROWS + 1 {
        ROWS
    } else {
        live.len()
    };
    let (own, later) = live.split_at(own);
    let log = Log::over(live.iter().map(|(_, delay)| *delay).max().unwrap_or(0));
    let names: Vec<String> = own.iter().map(|(s, _)| host(s.relay)).collect();
    let more = u64::try_from(later.len()).unwrap_or(u64::MAX);
    let more = match is_unread {
        true => format!("at least {} more", fmt::count(more)),
        false => format!("{} more sightings", fmt::count(more)),
    };
    let longest = |names: &[String]| {
        let name = |name: &String| width(&[("lab", name.clone())]);
        names.iter().map(name).fold(0.0, f64::max)
    };
    let widest = own
        .iter()
        .map(|(_, delay)| width(&figures(*delay)))
        .fold(0.0, f64::max);
    // wide: the name and the delay stand beside the track; narrow: over it
    let mut drawing = if narrow {
        Drawing::new(true, "ch-arrival n", 8.0, 8.0)
    } else {
        let left = longest(&names).max(width(&[("word", more.clone())])) + 16.0;
        Drawing::new(false, "ch-arrival", left, widest + 16.0)
    };
    let (top, row) = if narrow { (4.0, 40.0) } else { (6.0, 30.0) };
    let rows = own.len() + usize::from(!later.is_empty());
    let base = top + row * index(rows) + 4.0;
    // the baseline of the words of a row, and its track
    let places = |i: usize| {
        let y = top + row * index(i);
        if narrow {
            (y + 13.0, y + 27.0)
        } else {
            (y + row / 2.0 + 4.5, y + row / 2.0)
        }
    };
    if !narrow {
        // a rule of the grid crosses the tracks only: in a narrow box it would cross the names
        for (s, _) in &log.ticks {
            drawing.marks.push(Mark::Vertical {
                x: Pc(log.at(*s)),
                y0: Px(top),
                y1: Px(base),
                class: "grid",
            });
        }
    }
    for (i, ((_, delay), name)) in own.iter().zip(&names).enumerate() {
        let (words, track) = places(i);
        let figures = figures(*delay);
        let room = if narrow {
            drawing.plot() + 16.0 - width(&figures) - 12.0
        } else {
            drawing.left - 16.0
        };
        drawing.write(Text {
            x: Pc(0.0),
            dx: Px(-drawing.left),
            y: Px(words),
            anchor: Anchor::Start,
            class: "lab",
            parts: vec![("lab", cut(name, characters(room / NAME)))],
        });
        drawing.write(Text {
            x: Pc(1.0),
            dx: Px(drawing.right),
            y: Px(words),
            anchor: Anchor::End,
            class: "",
            parts: figures,
        });
        let x = log.place(*delay);
        drawing.marks.extend([
            Mark::Horizontal {
                y: Px(track + 0.5),
                class: "track",
            },
            Mark::Rect {
                x: Across::Share(Pc(0.0), Pc(x)),
                y: Px(track),
                height: Px(1.0),
                class: "lead-r",
            },
            Mark::Dot {
                x: Pc(x),
                y: Px(track + 0.5),
                radius: Px(5.0),
                class: "c-live".to_owned(),
                is_ring: false,
            },
        ]);
    }
    if !later.is_empty() {
        let (words, track) = places(own.len());
        drawing.write(Text {
            x: Pc(0.0),
            dx: Px(-drawing.left),
            y: Px(words),
            anchor: Anchor::Start,
            class: "word",
            parts: vec![("word", more)],
        });
        drawing.marks.push(Mark::Horizontal {
            y: Px(track + 0.5),
            class: "track",
        });
        let place =
            |(_, delay): &(&Arrival<'_>, i64)| fmt::whole((log.place(*delay) * PLACES).round());
        let places: BTreeSet<u64> = later.iter().map(place).collect();
        let marks = places.iter().map(|place| {
            let x = Px(fmt::float(*place) / PLACES * FIELD);
            format!("M{x} 0 L{x} {FIELD}")
        });
        drawing.marks.push(Mark::Paths {
            y: Px(track - 5.0),
            height: Px(10.0),
            paths: vec![Path::line(
                "line c-live".to_owned(),
                marks.collect::<Vec<_>>().join(" "),
            )],
        });
    }
    drawing.marks.push(Mark::Horizontal {
        y: Px(base + 0.5),
        class: "axis",
    });
    let ticks = log.ticks.iter().map(|(s, label)| Tick {
        at: log.at(*s),
        label: (*label).to_owned(),
        under: None,
        last: false,
    });
    axis::draw(&mut drawing, ticks.collect(), base);
    drawing
}

/// The host of a relay, and its scheme where it is not the common one: the numbers have the whole URL.
fn host(relay: &str) -> String {
    fmt::visible(relay.strip_prefix("wss://").unwrap_or(relay))
}

/// Whole characters that fit.
fn characters(room: f64) -> usize {
    usize::try_from(fmt::whole(room)).unwrap_or(0).max(3)
}

fn numbers(frame: &Frame<'_>, shown: &First<&Arrival<'_>>) -> Html {
    let words = ["Relay", "Presence", "Method", "First seen (UTC)"];
    let rows = shown.rows.iter().map(|s| {
        let after = match (s.method, s.delay_ms) {
            (Method::Live, Some(delay)) => Cell::Quantity(fmt::quantities(&fmt::delay(delay))),
            (Method::Live, None) => Cell::Missing(super::NO_NUMBER),
            (Method::Req, _) => Cell::Note("found by history".to_owned()),
            (Method::Neg, _) => Cell::Note("listed by NIP-77".to_owned()),
            (Method::Import, _) => Cell::Note("imported".to_owned()),
        };
        vec![
            Cell::Name(fmt::visible(s.relay), 1),
            Cell::Text(s.presence.to_owned()),
            Cell::Text(s.way.clone()),
            Cell::Text(fmt::moment(s.first_seen_ms, To::Milli)),
            after,
        ]
    });
    let words = words.into_iter().map(|name| Head::Words(name.to_owned()));
    let head = words.chain([Head::Number("After its date".to_owned())]);
    table(frame, head.collect(), rows.collect())
}
