//! The health of relays day by day: the census rounds of each day by outcome, and the daily medians of one relay.

use askama::Template;

use super::axis::{centre, index};
use super::columns::BAR;
use super::draw::{
    Across, Anchor, Drawing, Form, HATCH, Mark, Part, Path, Pc, Px, Text, block, portions, width,
};
use super::hit::{Hit, Tip};
use super::strips::{names, strips};
use super::{
    Axis, Cell, Chart, Column, Frame, Head, Panel, Plot, Value, both, by_reason, empty, figure,
    gaps, key, lines, low, no_rows, run, say, table,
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

/// The smallest strip of a relay under others: a column of a page at 320 px.
const SMALLEST: f64 = 236.0;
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
/// a day is a column of its rounds by outcome, and a day with no round is an empty place. One relay has the daily medians
/// of its open and read checks under its strip. The numbers of a day are in the table, and the drawing does not repeat
/// them, so that four relays leave the page its room (docs/spec/web.md#speed).
pub fn health_strip(frame: &Frame<'_>, first: i64, n: usize, relays: &[Health<'_>]) -> Chart {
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
    let numbers = numbers(frame, &plot, relays, &days);
    // one relay with one day, or no relay with a day: nothing stands beside another one
    let few = match days.as_slice() {
        [days] => Some(days),
        many => many
            .first()
            .filter(|_| many.iter().flatten().all(Option::is_none)),
    };
    let in_words = few.and_then(|days| {
        let plot = Plot {
            unit: "rounds",
            ..plot.clone()
        };
        super::alone(frame, &plot, &by_outcome(days), &numbers)
    });
    if let Some(in_words) = in_words {
        return in_words;
    }
    let outcomes = OUTCOMES.map(|(name, _, _, form)| (form, name.to_owned()));
    let key = |drawings: &mut dyn Iterator<Item = &Drawing>| {
        key(frame, outcomes.into_iter().chain(low(drawings)).collect())
    };
    let below = plot.x.words(plot.period);
    let (key, body) = if let [days] = days.as_slice() {
        let forms = [false, true].map(|narrow| alone(frame, &plot, days, narrow));
        let key = key(&mut forms.iter().flatten().map(|panel| &panel.drawing));
        (key, both(frame, forms, &below))
    } else {
        let drawings: Vec<Drawing> = days.iter().map(|days| small(&plot, days)).collect();
        let named = relays.iter().zip(&days).zip(&drawings).enumerate();
        let rows = named.map(|(i, ((relay, days), drawing))| {
            let name = fmt::visible(relay.relay);
            let id = format!("{}-{i}", frame.id);
            let svg = drawing.svg(frame, &id, &format!("{}: {name}", frame.what));
            (above(Some(name), latest(&plot, days).as_ref()), svg)
        });
        let axis = names(&plot.x.ticks(n, SMALLEST), SMALLEST);
        let body = strips(rows.collect(), axis, (below, empty(&plot, &drawings)));
        (key(&mut drawings.iter()), body)
    };
    figure(key, body, numbers)
}

/// The rounds of the days as numbers: an outcome that no round had is left out.
fn by_outcome(days: &[Option<&Day<'_>>]) -> Vec<Column> {
    let of = |(i, (name, ..)): (usize, &(&str, &str, f64, Form))| -> Column {
        let value = |day: &Option<&Day<'_>>| match day {
            None => Value::None(STOPPED),
            Some(day) => Value::Whole(day.rounds().get(i).copied().unwrap_or(0).into()),
        };
        ((*name).to_owned(), days.iter().map(value).collect())
    };
    let had_none = |values: &[Value]| values.contains(&Value::Whole(0.0));
    let columns = OUTCOMES.iter().enumerate().map(of);
    columns.filter(|(_, values)| !had_none(values)).collect()
}

/// One relay: its strip, and the medians under it.
fn alone(
    frame: &Frame<'_>,
    plot: &Plot<'_>,
    days: &[Option<&Day<'_>>],
    narrow: bool,
) -> Vec<Panel> {
    let label = latest(plot, days);
    // the label of a narrow box stands in the words over the strip
    let beside = label.as_ref().filter(|_| !narrow);
    let widest = beside.into_iter().flatten();
    let widest = widest.map(|label| width(label)).fold(0.0, f64::max);
    let room = if narrow { 0.0 } else { widest + 12.0 };
    let n = days.len();
    let under = medians(days).map(|medians| {
        let mut drawing = lines::draw(plot, &medians, n, narrow, room);
        // the strip over it says why these days are empty
        drawing.unsaid.retain(|(.., why)| *why != STOPPED);
        drawing
    });
    // one place for a day in both drawings
    let (left, right) = under
        .as_ref()
        .map_or((8.0, room.max(8.0)), |d| (d.left, d.right));
    let mut drawing = Drawing::new(narrow, "ch-rh", left, right);
    strip(&mut drawing, plot, days, TOP);
    hits(&mut drawing, plot, days);
    if let Some(label) = beside {
        write_beside(&mut drawing, label);
    }
    if under.is_some() {
        drawing.height = Px(TOP + STRIP + 4.0);
    } else {
        plot.x.draw(&mut drawing, n, TOP + STRIP);
    }
    let strip = Panel {
        what: format!("{}: rounds per day by outcome", frame.what),
        above: above(None, label.as_ref().filter(|_| narrow)),
        empty: empty(plot, [&drawing]),
        drawing,
    };
    let under = under.map(|drawing| Panel {
        what: format!("{}: open and read, median per day", frame.what),
        above: drawing.above("open and read, median per day, in ms"),
        empty: empty(plot, [&drawing]),
        drawing,
    });
    [strip].into_iter().chain(under).collect()
}

/// The rounds of each day under a pointer, by outcome.
fn hits(drawing: &mut Drawing, plot: &Plot<'_>, days: &[Option<&Day<'_>>]) {
    let n = days.len();
    for (k, day) in days.iter().enumerate() {
        let rounds = day.iter().flat_map(|day| OUTCOMES.iter().zip(day.rounds()));
        let rounds = rounds
            .filter(|(_, rounds)| *rounds > 0)
            .map(|((name, ..), rounds)| format!("{} {name}", fmt::count(rounds.into())))
            .map(|words| (words, String::new()));
        let stopped = day
            .is_none()
            .then(|| (STOPPED.to_owned(), String::new()))
            .into_iter();
        let lines = std::iter::once((plot.x.said(k), String::new()));
        let lines = lines.chain(rounds).chain(stopped).collect();
        let hit = Hit {
            x: Across::Share(Pc(index(k) / index(n)), Pc(1.0 / index(n))),
            y: Px(TOP),
            height: Px(STRIP),
            lit: None,
            tip: Tip::over(drawing, centre(k, n), TOP, f64::MIN, lines),
        };
        drawing.hits.push(hit);
    }
}

/// The strip of a relay under others.
fn small(plot: &Plot<'_>, days: &[Option<&Day<'_>>]) -> Drawing {
    const TOP: f64 = 2.0;
    let mut drawing = Drawing::bare("ch-rh", SMALLEST, TOP + STRIP + 2.0);
    strip(&mut drawing, plot, days, TOP);
    drawing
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

/// The room over the strip of one relay, for the words of a gap.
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

/// The days of one relay from `top` on. Each outcome is one path of all its days.
fn strip(drawing: &mut Drawing, plot: &Plot<'_>, days: &[Option<&Day<'_>>], top: f64) {
    let n = days.len();
    let column = |k: usize| {
        let half = BAR / 2.0 / index(n);
        (centre(k, n) - half, centre(k, n) + half)
    };
    let mut hatched = Vec::new();
    let stopped = gaps(n, |k| days.get(k)?.is_none().then_some(STOPPED));
    say(drawing, stopped, n, (top, STRIP));

    let mut paths = OUTCOMES.map(|(name, class, ..)| Path {
        class: class.to_owned(),
        d: String::new(),
        title: name,
    });
    let mut unknown: Vec<(usize, f64)> = Vec::new();
    for (k, day) in days.iter().enumerate() {
        let Some(day) = day else { continue };
        let parts = OUTCOMES.iter().zip(day.rounds());
        let parts: Vec<(f64, f64)> = parts
            .map(|((_, _, least, _), n)| (n.into(), *least))
            .collect();
        let mut floor = 1.0;
        for (path, height) in paths.iter_mut().zip(portions(&parts, STRIP)) {
            if height == 0.0 {
                continue;
            }
            if path.class == "hatchbox" {
                unknown.push((k, height));
                continue;
            }
            let above = floor - height / STRIP;
            path.d.push_str(&block(column(k), (above, floor)));
            floor = above;
        }
    }
    // a path is stretched with the box and would stretch its hatch, so neighbours with unknown rounds have one hatch, as
    // high as the highest of them needs, and the ground covers it where another needs less
    let mut ground = String::new();
    for days in unknown.chunk_by(|a, b| a.0 + 1 == b.0) {
        let (Some((first, _)), Some((last, _))) = (days.first(), days.last()) else {
            continue;
        };
        let most = days.iter().map(|(_, height)| *height).fold(0.0, f64::max);
        let title = format!("unknown rounds · {}", run(plot, *first, *last));
        let across = (column(*first).0, column(*last).1);
        hatched.extend(drawing.hatch(across, (top, most), title));
        for (k, height) in days.iter().filter(|(_, height)| *height < most) {
            let day = (index(*k) / index(n), index(k + 1) / index(n));
            ground.push_str(&block(day, (height / STRIP, most / STRIP)));
        }
    }
    let ground = Path {
        class: "plate".to_owned(),
        d: ground,
        title: "",
    };
    let paths = [ground].into_iter().chain(paths);
    if !hatched.is_empty() {
        drawing.marks.push(Mark::Hatches("hatchbox", hatched));
    }
    drawing.marks.push(Mark::Paths {
        y: Px(top),
        height: Px(STRIP),
        paths: paths.filter(|path| !path.d.is_empty()).collect(),
    });
    drawing.marks.push(Mark::Horizontal {
        y: Px(top + STRIP + 0.5),
        class: "axis",
    });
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
        let stopped = |k: usize| days.get(k)?.is_none().then_some(STOPPED);
        let own = by_reason(days.len(), stopped);
        for (first, last, _) in &own {
            let mut row = Vec::new();
            // the address is long: it stands once for all the days of its relay
            let is_top = many && *first == 0;
            row.extend(is_top.then(|| Cell::Name(fmt::visible(relay.relay), own.len())));
            row.push(Cell::Text(run(plot, *first, *last)));
            match days.get(*first).copied().flatten() {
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
