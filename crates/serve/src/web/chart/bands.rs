//! Coverage bands: which windows of `created_at` the sessions of a relay asked for, and with which result.

use askama::Template;
use bigbrotr_core::doc::Window;
use bigbrotr_core::{Method, session::Status};

use super::axis::Tick;
use super::draw::{Anchor, Drawing, Form, HATCH_MIN, Mark, Pc, Px, Text};
use super::{Cell, Frame, Head, figure, key, no_rows, table};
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

/// The windows of one relay and method: an item of the coverage resource (docs/spec/api.md#res-coverage).
#[derive(Clone, Copy, Debug)]
pub struct Band<'a> {
    /// Where a chart has more than one relay.
    pub relay: Option<&'a str>,
    pub method: Method,
    pub windows: &'a [Window],
    /// The share of the axis that `ok` windows cover, as the document gives it.
    pub covered: f64,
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
    result: Option<Status>,
}

/// Bands on one axis, the `created_at` seconds `axis.0..axis.1`, each with its method and its share beside it.
pub fn bands(frame: &Frame<'_>, axis: (u64, u64), bands: &[Band<'_>]) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<div class="strips">{% for (relay, method, covered, line) in rows %}<div class="strip"><p class="strip-l">{% if let Some(relay) = relay %}<span class="id">{{ relay }}</span> {% endif %}<code>{{ method }}</code> {{ covered }} covered</p>{{ line }}</div>{% endfor %}<div class="strip"><p class="strip-l"></p>{{ years }}</div></div><p class="chart-x"><code>created_at</code> (UTC), <span class="d nowrap">{{ from }}</span> to <span class="d nowrap">{{ to }}</span></p>"#,
        ext = "html"
    )]
    struct Strips {
        rows: Vec<(Option<String>, &'static str, Html, Html)>,
        years: Html,
        from: String,
        to: String,
    }
    if bands.is_empty() || axis.0 >= axis.1 {
        return no_rows(frame);
    }
    let drawn = band_lines(frame, axis, bands);
    let rows = bands.iter().zip(drawn.lines).map(|(band, line)| {
        let relay = band.relay.map(fmt::visible);
        (relay, band.method.as_str(), fmt::share(band.covered), line)
    });
    let body = Html::of(&Strips {
        rows: rows.collect(),
        years: drawn.years,
        from: fmt::day(day(axis.0)),
        to: fmt::day(day(axis.1)),
    });
    figure(frame, drawn.key, body, drawn.numbers)
}

/// The bands without their figure, for the rows of a table that has the relay, the method and the share in its cells.
pub fn band_lines(frame: &Frame<'_>, axis: (u64, u64), bands: &[Band<'_>]) -> Bands {
    let ticks = ticks(axis);
    let mut forms: Vec<Form> = Vec::new();
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let many = bands.iter().any(|band| band.relay.is_some());
    for (i, band) in bands.iter().enumerate() {
        let spans = spans(axis, band.windows);
        let name = band.relay.map(fmt::visible).unwrap_or_default();
        let drawing = draw(axis, band.method, &spans, &ticks, &mut forms);
        let what = [frame.what, &name, band.method.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(drawing.svg(frame, &format!("{}-{i}", frame.id), &what));
        for span in spans {
            let mut row = Vec::new();
            if many {
                row.push(Cell::Name(name.clone()));
            }
            row.extend([
                Cell::Text(band.method.as_str().to_owned()),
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
        years: years(&ticks),
        numbers: table(
            frame,
            head.map(|name| Head::Words(name.to_owned())).collect(),
            rows,
        ),
    }
}

/// The form of a result. A `neg` session is all or nothing (docs/spec/data.md#sessions).
fn form(method: Method, status: Status) -> Form {
    match status {
        Status::Ok => COVERED,
        Status::Open => RUNNING,
        status if status.covers_nothing() || method == Method::Neg => NOTHING,
        _ => PARTLY,
    }
}

/// The windows that meet the axis, and between them the times that none of them asked for, from the oldest on.
fn spans((from, to): (u64, u64), windows: &[Window]) -> Vec<Span> {
    let mut spans: Vec<Span> = windows
        .iter()
        .filter(|w| w.t_from < w.t_to && w.t_from < to && w.t_to > from)
        .map(|w| Span {
            from: w.t_from,
            to: w.t_to,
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
fn draw(
    axis: (u64, u64),
    method: Method,
    spans: &[Span],
    ticks: &[Tick],
    forms: &mut Vec<Form>,
) -> Drawing {
    let mut drawing = Drawing::bare("ch-band", SMALLEST, HEIGHT);
    for layer in [RUNNING, NOTHING, PARTLY, COVERED, GAP] {
        for span in spans {
            let (form, least, result) = match span.result {
                Some(status) => (form(method, status), 2.0, status.as_str()),
                None => (GAP, HATCH_MIN, NEVER),
            };
            if form != layer {
                continue;
            }
            if !forms.contains(&form) {
                forms.push(form);
            }
            let title = format!(
                "{} · {} to {} · {result}",
                method.as_str(),
                second(span.from),
                second(span.to)
            );
            let across = (place(axis, span.from), place(axis, span.to));
            drawing.span(across, least, (0.0, HEIGHT), form, &title);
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

/// The names of the ticks under the bands, or over them in the head of a column. The words of the chart say the axis to
/// a reader who does not see it.
fn years(ticks: &[Tick]) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<svg class="ch ch-yticks" width="100%" height="16" aria-hidden="true">{% for text in texts %}<text x="{{ text.x }}" y="{{ text.y }}" class="{{ text.class }}"{% if text.anchor == Anchor::Middle %} text-anchor="middle"{% else if text.anchor == Anchor::End %} text-anchor="end"{% endif %}>{% for (_, words) in text.parts %}{{ words }}{% endfor %}</text>{% endfor %}</svg>"#,
        ext = "html"
    )]
    struct Years {
        texts: Vec<Text>,
    }
    let texts = ticks.iter().map(|tick| {
        let parts = vec![("tick", tick.label.clone())];
        let half = super::draw::width(&parts) / 2.0;
        Text {
            x: Pc(tick.at),
            dx: Px(0.0),
            y: Px(12.0),
            anchor: match tick.at * SMALLEST {
                x if x < half => Anchor::Start,
                x if x > SMALLEST - half => Anchor::End,
                _ => Anchor::Middle,
            },
            class: "tick",
            parts,
        }
    });
    Html::of(&Years {
        texts: texts.collect(),
    })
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
