//! Coverage bands: which windows of `created_at` the sessions of a relay asked for, and with which result.

use askama::Template;
use bigbrotr_core::doc::{MethodCoverage, RelayCoverage, Window};
use bigbrotr_core::{Method, session::Status};

use super::axis::Tick;
use super::draw::{Across, Drawing, Form, HATCH_MIN, Mark, Pc, Px};
use super::hit::{Hit, LEAST, Tip};
use super::strips::{names, strips};
use super::{Cell, Chart, Frame, Head, figure, key, no_rows, table};
use crate::web::fmt::{self, To};
use crate::web::html::Html;

/// The words of a time that no session asked for (docs/spec/web.md#relay).
const NEVER: &str = "never asked = unknown, not empty";

const COVERED: Form = &[("cell-full", 2.0, 8.0)];
const PARTLY: Form = &[("cell-half", 0.5, 11.0), ("cell-halffill", 6.0, 6.0)];
const NOTHING: Form = &[("cell-ring", 0.75, 10.5)];
const RUNNING: Form = &[("band-out", 1.0, 10.0)];
const GAP: Form = &[("hatchbox", 0.0, HEIGHT)];

const HEIGHT: f64 = 12.0;
/// The smallest band: the least width of its column in a table (`td.bandc` of the stylesheet).
const SMALLEST: f64 = 160.0;
const DAY: u64 = 86_400;

/// The windows of one relay, by one method or by all of them (docs/spec/api.md#res-coverage).
#[derive(Clone, Debug)]
pub struct Band<'a> {
    /// Where a chart has more than one relay.
    relay: Option<&'a str>,
    /// The one method of the band.
    method: Option<Method>,
    /// Each with the method that it is of; none for one that `ok` sessions of any method cover.
    windows: Vec<(Option<Method>, &'a Window)>,
    /// The share of the axis that `ok` windows cover, as the document gives it.
    covered: f64,
}

impl<'a> Band<'a> {
    pub fn of_method(
        relay: Option<&'a str>,
        method: Method,
        windows: &'a [Window],
        covered: f64,
    ) -> Band<'a> {
        Band {
            relay,
            method: Some(method),
            windows: windows.iter().map(|w| (Some(method), w)).collect(),
            covered,
        }
    }

    /// What the methods of `item` gave together. A window that failed by more than one of them is of the one that covers a
    /// part of it: a `neg` session that did not end `ok` covers nothing.
    pub fn of_relay(item: &'a RelayCoverage) -> Band<'a> {
        let covered = item.covered_share.unwrap_or_default();
        if let [one] = &item.methods[..] {
            return Band::of_method(Some(&item.relay), one.method, &item.windows, covered);
        }
        let failed_by = |window: &Window| {
            let has = |of: &&MethodCoverage| {
                let mut own = of.windows.iter();
                own.any(|w| {
                    w.status == window.status && w.t_from < window.t_to && window.t_from < w.t_to
                })
            };
            let by: Vec<Method> = item
                .methods
                .iter()
                .filter(has)
                .map(|of| of.method)
                .collect();
            by.iter()
                .copied()
                .find(|m| *m != Method::Neg)
                .or(by.first().copied())
        };
        let windows = item.windows.iter();
        Band {
            relay: Some(&item.relay),
            method: None,
            windows: windows
                .map(|w| ((w.status != Status::Ok).then(|| failed_by(w)).flatten(), w))
                .collect(),
            covered,
        }
    }
}

/// The bands of a list, in its order, for the cells of its table: the years of their one axis stand in the head of the
/// column.
#[derive(Clone, Debug)]
pub struct Bands {
    pub key: Html,
    pub lines: Vec<Html>,
    pub years: Html,
    pub numbers: Html,
}

/// A window of a band as it is drawn and as the numbers print it, or a time that was never asked.
struct Span {
    from: u64,
    to: u64,
    method: Option<Method>,
    result: Option<Status>,
}

/// Bands on one axis, the `created_at` seconds `axis.0..axis.1`, each with its method and its share beside it.
pub fn bands(frame: &Frame<'_>, axis: (u64, u64), bands: &[Band<'_>]) -> Chart {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(relay) = relay %}<span class="id">{{ relay }}</span> {% endif %}{% if let Some(method) = method %}<code>{{ method.as_str() }}</code> {% endif %}{{ covered }} covered"#,
        ext = "html"
    )]
    struct Words {
        relay: Option<String>,
        method: Option<Method>,
        covered: Html,
    }
    #[derive(Template)]
    #[template(
        source = r#"dates of the events (UTC), <span class="d nowrap">{{ from }}</span> to <span class="d nowrap">{{ to }}</span>"#,
        ext = "html"
    )]
    struct Below {
        from: String,
        to: String,
    }
    if bands.is_empty() || axis.0 >= axis.1 {
        return no_rows(frame);
    }
    let drawn = drawn(frame, axis, bands, Some(frame.id));
    let rows = bands.iter().zip(drawn.lines).map(|(band, line)| {
        let words = Words {
            relay: band.relay.map(fmt::visible),
            method: band.method,
            covered: fmt::share(band.covered),
        };
        (Html::of(&words), line)
    });
    let below = Html::of(&Below {
        from: fmt::day(day(axis.0)),
        to: fmt::day(day(axis.1)),
    });
    let body = strips(rows.collect(), drawn.years, below);
    figure(drawn.key, body, drawn.numbers)
}

/// The bands without their figure, for the rows of a table that has the relay, the method and the share in its cells.
pub fn band_lines(frame: &Frame<'_>, axis: (u64, u64), bands: &[Band<'_>]) -> Bands {
    drawn(frame, axis, bands, None)
}

/// `numbers`: the table of the numbers, where the page has it.
fn drawn(frame: &Frame<'_>, axis: (u64, u64), bands: &[Band<'_>], numbers: Option<&str>) -> Bands {
    let ticks = ticks(axis);
    let mut forms: Vec<Form> = Vec::new();
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let many = bands.iter().any(|band| band.relay.is_some());
    for (i, band) in bands.iter().enumerate() {
        let spans = spans(axis, &band.windows);
        let name = band.relay.map(fmt::visible).unwrap_or_default();
        let drawing = draw(axis, &spans, &ticks, &mut forms);
        let what = [frame.what, &name, band.method.map_or("", Method::as_str)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(drawing.drawn(numbers, (frame.id, i == 0), &what));
        for span in spans {
            let mut row = Vec::new();
            if many {
                row.push(Cell::Name(name.clone(), 1));
            }
            row.extend([
                Cell::Text(
                    span.method
                        .or(band.method)
                        .map_or("any", Method::as_str)
                        .to_owned(),
                ),
                Cell::Text(second(span.from)),
                Cell::Text(second(span.to)),
                match span.result {
                    Some(status) => Cell::Text(status.as_str().to_owned()),
                    None => Cell::Gap(1, NEVER),
                },
            ]);
            rows.push(row);
        }
    }
    let head = many.then_some("Relay").into_iter();
    let head = head.chain(["Method", "From (UTC)", "To (UTC), not included", "Result"]);
    let words = [
        (COVERED, "ok: covered"),
        (PARTLY, "covered up to a point"),
        (NOTHING, "covers nothing"),
        (RUNNING, "still running"),
        (GAP, NEVER),
    ];
    let parts = words.into_iter().filter(|(form, _)| forms.contains(form));
    Bands {
        key: key(frame, parts.map(|(f, w)| (f, w.to_owned())).collect()),
        lines,
        years: names(&ticks, SMALLEST),
        numbers: table(
            frame,
            head.map(|name| Head::Words(name.to_owned())).collect(),
            rows,
        ),
    }
}

/// The form of a result. A `neg` session covers its window when it ends `ok` or when the room of `wanted` cut it: its
/// row then holds the stretch that it covers (docs/spec/data.md#sessions).
fn form(method: Option<Method>, status: Status) -> Form {
    match status {
        Status::Ok => COVERED,
        Status::Open => RUNNING,
        Status::NoCredit => PARTLY,
        status if status.covers_nothing() || method == Some(Method::Neg) => NOTHING,
        _ => PARTLY,
    }
}

/// The windows that meet the axis, and between them the times that none of them asked for, from the oldest on.
fn spans((from, to): (u64, u64), windows: &[(Option<Method>, &Window)]) -> Vec<Span> {
    let mut spans: Vec<Span> = windows
        .iter()
        .filter(|(_, w)| w.t_from < w.t_to && w.t_from < to && w.t_to > from)
        .map(|(method, w)| Span {
            from: w.t_from,
            to: w.t_to,
            method: *method,
            result: Some(w.status),
        })
        .collect();
    spans.sort_by_key(|span| (span.from, span.to));
    let mut asked = from;
    let mut gaps = Vec::new();
    for next in spans.iter().map(|s| (s.from, s.to)).chain([(to, to)]) {
        if next.0 > asked {
            gaps.push(Span {
                from: asked,
                to: next.0,
                method: None,
                result: None,
            });
        }
        asked = asked.max(next.1);
    }
    spans.extend(gaps);
    spans.sort_by_key(|span| (span.from, span.to));
    spans
}

/// The place of a second on the axis.
fn place((from, to): (u64, u64), second: u64) -> f64 {
    fmt::ratio(second.clamp(from, to) - from, to - from)
}

/// The spans over each other in the order of what they say: a window that an `ok` session covers is covered, whatever
/// another session of it ended with; and a time never asked is seen, however short.
fn draw(axis: (u64, u64), spans: &[Span], ticks: &[Tick], forms: &mut Vec<Form>) -> Drawing {
    let mut drawing = Drawing::bare("ch-band", SMALLEST, HEIGHT);
    for layer in [RUNNING, NOTHING, PARTLY, COVERED, GAP] {
        for span in spans {
            let (form, least, result) = match span.result {
                Some(status) => (form(span.method, status), 2.0, status.as_str()),
                None => (GAP, HATCH_MIN, NEVER),
            };
            if form != layer {
                continue;
            }
            if !forms.contains(&form) {
                forms.push(form);
            }
            let (from, to) = (place(axis, span.from), place(axis, span.to));
            drawing.span((from, to), least, (0.0, HEIGHT), form);
            if (to - from) * SMALLEST < LEAST {
                continue;
            }
            let x = Across::Share(Pc(from), Pc(to - from));
            let said = match span.method {
                Some(method) => format!("{} · {result}", method.as_str()),
                None => result.to_owned(),
            };
            let lines = vec![
                (said, String::new()),
                (
                    format!("{} to {}", second(span.from), second(span.to)),
                    String::new(),
                ),
            ];
            let hit = Hit {
                x,
                y: Px(0.0),
                height: Px(HEIGHT),
                lit: None,
                tip: Tip::over(&drawing, f64::midpoint(from, to), 0.0, f64::MIN, lines),
            };
            drawing.hits.push(hit);
        }
    }
    drawing
        .marks
        .extend(ticks.iter().map(|tick| Mark::Vertical {
            x: Pc(tick.at),
            y0: Px(-3.0),
            y1: Px(HEIGHT + 3.0),
            class: "yr",
        }));
    drawing
}

/// The starts of years, of months or of days, with room for their names in the smallest band.
fn ticks(axis: (u64, u64)) -> Vec<Tick> {
    let months = |second: u64| {
        let (year, month, _) = fmt::civil(day(second));
        year * 12 + month - 1
    };
    let (first, last) = (months(axis.0), months(axis.1));
    let span = usize::try_from(last - first).unwrap_or(0);
    // so many months from one tick to the next, and the width of a name; no tick on an axis of more than 5,000 years
    let steps = [1, 2, 3, 6, 12, 24, 60, 120, 240, 600, 1200, 6000, 12_000];
    let fits = |step: &usize| {
        let room = if step.is_multiple_of(12) { 32.0 } else { 50.0 };
        super::axis::index(span / step) * room <= SMALLEST
    };
    let Some(step) = steps.into_iter().find(fits) else {
        return Vec::new();
    };
    let step = i64::try_from(step).unwrap_or(i64::MAX);
    let from = first.div_euclid(step) * step;
    let ticks = (0..=8).map(|i| from + i * step).filter_map(|month| {
        let (year, month) = (month.div_euclid(12), month.rem_euclid(12) + 1);
        let start = fmt::first_day(year, month);
        let start = u64::try_from(start).ok()?.checked_mul(DAY)?;
        (start >= axis.0 && start < axis.1).then(|| Tick {
            at: place(axis, start),
            label: if step % 12 == 0 {
                format!("{year:04}")
            } else {
                format!("{year:04}-{month:02}")
            },
            under: None,
            last: false,
        })
    });
    ticks.collect()
}

/// The day of a `created_at`, since 1970-01-01.
fn day(second: u64) -> i64 {
    i64::try_from(second / DAY).unwrap_or(i64::MAX)
}

/// A `created_at` to the second, as a column that says UTC writes it.
fn second(second: u64) -> String {
    let of_day = i64::try_from(second % DAY * 1000).unwrap_or_default();
    format!(
        "{} {}",
        fmt::day(day(second)),
        fmt::clock(of_day, To::Second)
    )
}
