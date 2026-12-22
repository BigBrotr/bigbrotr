//! The health of relays day by day: the census rounds of each day by outcome, and the daily medians of one relay.

use askama::Template;

use super::axis::{centre, index};
use super::columns::{BAR, slot};
use super::draw::{Anchor, Drawing, Form, HATCH, HATCH_MIN, Mark, Part, Pc, Px, Text, portions};
use super::{
    Axis, Cell, Column, Frame, Head, Panel, Plot, Value, both, draw_gaps, figure, hatches, key,
    lines, no_rows, table,
};
use crate::web::fmt;
use crate::web::html::Html;

/// The words of a day with no round: nothing was measured (docs/spec/web.md#relay).
const STOPPED: &str = "census stopped: unknown";
/// The words of a day with rounds and no median: no check of it opened, or none read.
const NO_TIME: &str = "no time measured";

/// The outcomes from the floor of a day up, each with its class, the least height that is seen, and its form in the
/// key. Unknown is the hatch, and higher, so that it reads as one.
const OUTCOMES: [(&str, &str, f64, Form); 5] = [
    ("answered", "seg-ans", 2.0, &[("seg-ans", 0.0, 14.0)]),
    ("limited", "seg-lim", 2.0, &[("seg-lim", 0.0, 14.0)]),
    ("refused", "seg-ref", 2.0, &[("seg-ref", 0.0, 14.0)]),
    ("failed", "seg-fail", 2.0, &[("seg-fail", 0.0, 14.0)]),
    ("unknown", "hatchbox", 4.0, HATCH),
];

/// The height of a day in its strip: all rounds of the day.
const STRIP: f64 = 40.0;

/// The rounds of one UTC day by outcome, and the medians of its open and read checks: a day of `health_days` of the
/// relay document (docs/spec/api.md#res-relay).
#[derive(Clone, Debug)]
pub struct Day<'a> {
    /// `YYYY-MM-DD`.
    pub day: &'a str,
    pub answered: u32,
    pub limited: u32,
    pub refused: u32,
    pub failed: u32,
    pub unknown: u32,
    pub open_p50_ms: Option<u64>,
    pub read_p50_ms: Option<u64>,
}

impl Day<'_> {
    /// In the order of `OUTCOMES`.
    fn rounds(&self) -> [u32; 5] {
        let Day {
            answered,
            limited,
            refused,
            failed,
            unknown,
            ..
        } = self;
        [*answered, *limited, *refused, *failed, *unknown]
    }

    fn all(&self) -> u64 {
        self.rounds().into_iter().map(u64::from).sum()
    }
}

#[derive(Clone, Debug)]
pub struct Health<'a> {
    pub relay: &'a str,
    /// The days with a round. A day of the chart that is not here had none.
    pub days: Vec<Day<'a>>,
}

/// The `n` UTC days from `first` (days since 1970-01-01) of each relay as a strip, under each other on one time axis:
/// a day is a column of its rounds by outcome, and a day with no round is the hatch. One relay has the daily medians
/// of its open and read checks under its strip.
pub fn health_strip(frame: &Frame<'_>, first: i64, n: usize, relays: &[Health<'_>]) -> Html {
    let plot = Plot {
        x: Axis::Days { first },
        period: "Day",
        unit: "ms",
    };
    if n == 0 || relays.is_empty() {
        return no_rows(frame);
    }
    let days: Vec<Vec<Option<&Day<'_>>>> = relays
        .iter()
        .map(|relay| {
            let of = |k| {
                let key = plot.x.key(k);
                let mut days = relay.days.iter();
                days.find(|day| day.day == key && day.all() > 0)
            };
            (0..n).map(of).collect()
        })
        .collect();
    let medians = match days.as_slice() {
        [days] => medians(days),
        _ => None,
    };
    let labels = days.iter().map(|days| latest(&plot, days));
    let labels: Vec<Option<[Vec<Part>; 2]>> = labels.collect();
    let widest = labels.iter().flatten().flatten();
    let widest = widest
        .map(|label| super::draw::width(label))
        .fold(0.0, f64::max);
    let forms = [false, true].map(|narrow| {
        // the labels of a narrow box stand in the words over each strip
        let room = if narrow { 0.0 } else { widest + 12.0 };
        let under = medians
            .as_ref()
            .map(|medians| lines::draw(&plot, medians, n, narrow, room));
        // one place for a day in every drawing
        let sides = under
            .as_ref()
            .map_or((8.0, room.max(8.0)), |d| (d.left, d.right));
        let mut panels = Vec::new();
        for (i, ((relay, days), label)) in relays.iter().zip(&days).zip(&labels).enumerate() {
            let last = under.is_none() && i + 1 == relays.len();
            let mut drawing = Drawing::new(narrow, "ch-rh", sides.0, sides.1);
            strip(&mut drawing, &plot, days, last);
            if let Some(label) = label.as_ref().filter(|_| !narrow) {
                write_beside(&mut drawing, label);
            }
            let name = (relays.len() > 1).then(|| fmt::visible(relay.relay));
            panels.push(Panel {
                what: match &name {
                    Some(name) => format!("{}: {name}", frame.what),
                    None => format!("{}: rounds per day by outcome", frame.what),
                },
                above: above(name, label.as_ref().filter(|_| narrow)),
                drawing,
            });
        }
        panels.extend(under.map(|drawing| Panel {
            what: format!("{}: open and read, median per day", frame.what),
            above: Html::text("open and read, median per day, in ms"),
            drawing,
        }));
        panels
    });
    let outcomes = OUTCOMES.map(|(name, _, _, form)| (form, name.to_owned()));
    let hatched = hatches(forms.iter().flatten().map(|panel| &panel.drawing));
    let key = key(frame, outcomes.into_iter().chain(hatched).collect());
    let below = plot.x.words(plot.period, n);
    let numbers = numbers(frame, &plot, relays, &days);
    figure(frame, key, both(frame, forms, &below), numbers)
}

/// The medians as two lines; none where no day has one.
fn medians(days: &[Option<&Day<'_>>]) -> Option<[Column; 2]> {
    let line = |name: &str, of: fn(&Day<'_>) -> Option<u64>| -> Column {
        let value = |day: &Option<&Day<'_>>| match day {
            None => Value::None(STOPPED),
            Some(day) => of(day).map_or(Value::None(NO_TIME), |ms| Value::Whole(fmt::float(ms))),
        };
        (name.to_owned(), days.iter().map(value).collect())
    };
    let lines = [
        line("open", |day| day.open_p50_ms),
        line("read", |day| day.read_p50_ms),
    ];
    let mut values = lines.iter().flat_map(|(_, values)| values);
    values.any(|v| v.number().is_some()).then_some(lines)
}

/// The words over a strip: the relay where there are more, and in a narrow box the rounds of the last day.
fn above(name: Option<String>, latest: Option<&[Vec<Part>; 2]>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(name) = name %}<span class="id">{{ name }}</span>{% else %}census rounds per day, by outcome{% endif %}{% if let Some([rounds, day]) = latest %}; {% for (_, words) in rounds %}{{ words }}{% endfor %} {% for (_, words) in day %}{{ words }}{% endfor %}{% endif %}"#,
        ext = "html"
    )]
    struct Above<'a> {
        name: Option<String>,
        latest: Option<&'a [Vec<Part>; 2]>,
    }
    Html::of(&Above { name, latest })
}

/// The answered rounds of the last day, and that day; none where it had no round.
fn latest(plot: &Plot<'_>, days: &[Option<&Day<'_>>]) -> Option<[Vec<Part>; 2]> {
    let day = (*days.last()?)?;
    let rounds = vec![
        ("val", fmt::count(day.answered.into())),
        ("word", format!(" of {} answered", fmt::count(day.all()))),
    ];
    let day = vec![
        ("word", "on ".to_owned()),
        ("val", plot.x.short(days.len() - 1)),
    ];
    Some([rounds, day])
}

/// The room over a strip, for the words of a gap.
const TOP: f64 = 24.0;

/// Two lines at the right of a strip.
fn write_beside(drawing: &mut Drawing, label: &[Vec<Part>; 2]) {
    for (parts, y) in label.iter().zip([TOP + 16.0, TOP + 32.0]) {
        drawing.write(Text {
            x: Pc(1.0),
            dx: Px(12.0),
            y: Px(y),
            anchor: Anchor::Start,
            class: "",
            parts: parts.clone(),
        });
    }
}

/// The days of one relay. `axis`: under its last strip, a chart has the days.
fn strip(drawing: &mut Drawing, plot: &Plot<'_>, days: &[Option<&Day<'_>>], axis: bool) {
    let n = days.len();
    let rounds = |day: &Option<&Day<'_>>| match day {
        Some(day) => Value::Whole(fmt::float(day.all())),
        None => Value::None(STOPPED),
    };
    let column = [(String::new(), days.iter().map(rounds).collect())];
    draw_gaps(drawing, plot, &column, n, (TOP, STRIP));
    for (k, day) in days.iter().enumerate() {
        let Some(day) = day else { continue };
        let rounds = day.rounds();
        let words: Vec<String> = OUTCOMES
            .iter()
            .zip(rounds)
            .map(|((name, ..), count)| format!("{name} {}", fmt::count(count.into())))
            .collect();
        let title = format!("{} · {}", plot.x.key(k), words.join(" · "));
        let parts: Vec<(f64, f64)> = OUTCOMES
            .iter()
            .zip(rounds)
            .map(|((_, _, least, _), count)| (count.into(), *least))
            .collect();
        let mut floor = TOP + STRIP;
        for ((_, class, ..), height) in OUTCOMES.iter().zip(portions(&parts, STRIP)) {
            floor -= height;
            if height == 0.0 {
                continue;
            }
            if *class == "hatchbox" {
                let half = BAR / 2.0 / index(n);
                let across = (centre(k, n) - half, centre(k, n) + half);
                let form = [(*class, floor, height)];
                drawing.span(across, HATCH_MIN, (floor, height), &form, &title);
            } else {
                drawing.marks.push(Mark::Rect {
                    x: slot(k, n, BAR),
                    y: Px(floor),
                    height: Px(height),
                    class,
                    title: title.clone(),
                });
            }
        }
    }
    drawing.marks.push(Mark::Horizontal {
        y: Px(TOP + STRIP + 0.5),
        class: "axis",
    });
    if axis {
        plot.x.draw(drawing, n, TOP + STRIP);
    } else {
        drawing.height = Px(TOP + STRIP + 4.0);
    }
}

fn numbers(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    relays: &[Health<'_>],
    days: &[Vec<Option<&Day<'_>>>],
) -> Html {
    let many = relays.len() > 1;
    let mut head = Vec::new();
    head.extend(many.then(|| Head::Words("Relay".to_owned())));
    head.push(Head::Words(plot.x.head(plot.period)));
    let names = [
        "Rounds", "Answered", "Limited", "Refused", "Failed", "Unknown",
    ];
    let medians = ["Open, median", "Read, median"];
    let numbers = names.iter().chain(&medians);
    head.extend(numbers.map(|name| Head::Number((*name).to_owned())));
    let median = |ms: Option<u64>| match ms {
        Some(ms) => Cell::Quantity(fmt::quantity(&fmt::count(ms), "ms")),
        None => Cell::Missing(NO_TIME),
    };
    let mut rows = Vec::new();
    for (relay, days) in relays.iter().zip(days) {
        for (k, day) in days.iter().enumerate() {
            let mut row = Vec::new();
            row.extend(many.then(|| Cell::Name(fmt::visible(relay.relay))));
            row.push(Cell::Text(plot.x.key(k)));
            match day {
                None => row.push(Cell::Gap(names.len() + medians.len(), STOPPED)),
                Some(day) => {
                    row.push(Cell::Number(fmt::count(day.all())));
                    let rounds = day.rounds().into_iter();
                    row.extend(rounds.map(|count| Cell::Number(fmt::count(count.into()))));
                    row.extend([median(day.open_p50_ms), median(day.read_p50_ms)]);
                }
            }
            rows.push(row);
        }
    }
    table(frame, head, rows)
}
