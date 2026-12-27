//! Coverage bands: which windows of `created_at` the sessions of a relay asked for, and with which result.

use std::cmp::Ordering;

use askama::Template;
use bigbrotr_core::doc::{MethodCoverage, RelayCoverage, Window};
use bigbrotr_core::{Method, session::Status};

use super::axis::{Tick, index};
use super::draw::{Across, Anchor, Drawing, FIELD, Form, Hatch, Mark, Path, Pc, Px};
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
/// The forms of the windows in the order of what they say.
const LAYERS: [Form; 4] = [RUNNING, NOTHING, PARTLY, COVERED];

const HEIGHT: f64 = 12.0;
/// The smallest band: the least width of its column in a table (`td.bandc` of the stylesheet).
const SMALLEST: f64 = 160.0;
/// The least width of a piece, a share of the band: 2 px of the smallest one.
const THIN: f64 = 2.0 / SMALLEST;
/// The least pixels of a hatch in every box: two steps of its pattern.
const HATCHED: f64 = 12.0;
/// The pieces that all the bands of a chart have room for, where the words of a window under a pointer take the room of
/// `WORDS` of them: a page keeps its bytes (docs/spec/web.md#speed).
const ROOM: usize = 400;
const WORDS: usize = 5;
/// The part of that room that a band has at least, and at most: 2 px for each piece in the smallest one. More windows than
/// a band has room for share its pieces.
const LEAST_PIECES: usize = 20;
const MOST_PIECES: usize = 80;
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
    let spans: Vec<Vec<Span>> = bands.iter().map(|band| spans(axis, band)).collect();
    let most = (ROOM / bands.len().max(1)).clamp(LEAST_PIECES, MOST_PIECES);
    let pieces = spans.iter().map(|spans| pieces(axis, spans, most));
    let pieces: Vec<Vec<Piece>> = pieces.collect();
    let room = ROOM.saturating_sub(pieces.iter().map(Vec::len).sum()) / WORDS;
    let said = each(room, spans.iter().map(|spans| wide(axis, spans).count()));
    for (i, ((band, spans), pieces)) in bands.iter().zip(spans).zip(pieces).enumerate() {
        let name = band.relay.map(fmt::visible).unwrap_or_default();
        for (form, _) in &pieces {
            if !forms.contains(form) {
                forms.push(*form);
            }
        }
        let mut drawing = draw(&pieces);
        drawing.marks.push(Mark::Years {
            at: ticks.iter().map(|tick| Pc(tick.at)).collect(),
            y0: Px(-3.0),
            y1: Px(HEIGHT + 3.0),
        });
        say(&mut drawing, axis, &spans, said);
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
                Cell::Text(span.method.map_or("any", Method::as_str).to_owned()),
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
fn spans((from, to): (u64, u64), band: &Band<'_>) -> Vec<Span> {
    let mut spans: Vec<Span> = band
        .windows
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
                method: band.method,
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

impl Span {
    fn form(&self) -> Form {
        self.result.map_or(GAP, |status| form(self.method, status))
    }

    /// Its place on the band, in shares of it.
    fn place(&self, axis: (u64, u64)) -> (f64, f64) {
        (place(axis, self.from), place(axis, self.to))
    }
}

/// A part of a band in one form, from where to where in shares of it.
type Piece = (Form, (f64, f64));

/// The pieces of a band: its windows in their forms. Where there are more than `most`, each of so many parts of the band has
/// the form that says the most of those in it; one that holds a covered and another time is covered in part.
fn pieces(axis: (u64, u64), spans: &[Span], most: usize) -> Vec<Piece> {
    // the sessions of the last day ended before the day did: the rest of it is no hole
    let is_rest = |span: &Span| {
        let is_last = span.to == axis.1 && span.to - span.from < DAY;
        span.result.is_none() && is_last && is_thin(span.place(axis))
    };
    let pieces: Vec<Piece> = spans
        .iter()
        .filter(|span| !is_rest(span))
        .map(|span| (span.form(), span.place(axis)))
        .collect();
    if pieces.len() <= most {
        return pieces;
    }
    let part = |k: usize| {
        let (from, to) = (index(k) / index(most), index(k + 1) / index(most));
        let of = || {
            pieces
                .iter()
                .filter(move |(_, at)| at.0 < to && from < at.1)
        };
        let is_covered = of().any(|(form, at)| *form == COVERED && at.0 <= from && to <= at.1)
            || of().all(|(form, _)| *form == COVERED);
        let has = |layer: &Form| of().any(|(form, _)| form == layer);
        let form = match LAYERS.into_iter().rfind(has) {
            Some(form) if form == COVERED && !is_covered => PARTLY,
            Some(form) => form,
            None => of().next()?.0,
        };
        Some((form, (from, to)))
    };
    let parts: Vec<_> = (0..most).filter_map(part).collect();
    let runs = parts.chunk_by(|a, b| a.0 == b.0);
    let run = |run: &[Piece]| {
        let ((form, first), (_, last)) = (run.first()?, run.last()?);
        Some((*form, (first.0, last.1)))
    };
    runs.filter_map(run).collect()
}

/// The pieces over each other in the order of what they say: a window that an `ok` session covers is covered, whatever
/// another session of it ended with. Each piece is seen, however short, and hides none beside it: a hatch lies under the
/// windows, and a thin one breaks them too. Each form is one path.
fn draw(pieces: &[Piece]) -> Drawing {
    let mut drawing = Drawing::bare("ch-band", SMALLEST, HEIGHT);
    drawing.has_ground = true;
    let gaps = pieces.iter().filter(|(form, _)| *form == GAP);
    let gaps: Vec<(f64, f64)> = gaps.map(|(_, at)| *at).collect();
    hatch(&mut drawing, gaps.iter().copied().flat_map(never));
    let (thin, mut under): (Vec<_>, Vec<_>) = gaps.into_iter().partition(|at| is_thin(*at));
    let mut paths: Vec<Path> = Vec::new();
    for layer in LAYERS {
        let places = pieces.iter().filter(|(form, _)| *form == layer);
        let places: Vec<(f64, f64)> = places.map(|(_, at)| seen(*at)).collect();
        // over another piece it stands on the ground of the page, so that this one does not show through it
        let is_over = |at: &&(f64, f64)| under.iter().any(|o| at.0 < o.1 && o.0 < at.1);
        let ground = places.iter().filter(is_over);
        let ground = ground.map(|at| piece(*at, (0.0, 1.0))).collect();
        paths.push(Path::line("plate".to_owned(), ground));
        paths.extend(layer.iter().map(|(class, top, height)| {
            let down = (top / HEIGHT, (top + height) / HEIGHT);
            let d = places.iter().map(|at| piece(*at, down)).collect();
            Path::line((*class).to_owned(), d)
        }));
        under.extend(places);
    }
    drawing.push_paths((0.0, HEIGHT), paths);
    let breaks = thin.into_iter().map(seen);
    let breaks = breaks.map(|(from, to)| Across::Share(Pc(from), Pc(to - from)));
    hatch(&mut drawing, breaks);
    drawing
}

/// `at` as a box of a path, from `top` to `floor` of the band.
fn piece(at: (f64, f64), (top, floor): (f64, f64)) -> String {
    let [from, to, top, floor] = [at.0, at.1, top, floor].map(|v| (v * FIELD).round());
    format!("M{from} {floor}V{top}H{to}V{floor}Z")
}

/// The hatch of a time that nobody asked for, as it lies under the windows: as wide as the time, and where a box may give
/// it fewer than `HATCHED` pixels, these from its start on, or up to the end of the band.
fn never((from, to): (f64, f64)) -> impl Iterator<Item = Across> {
    let is_short = (to - from) * SMALLEST < HATCHED;
    let least = match (from * SMALLEST + HATCHED).total_cmp(&SMALLEST) {
        Ordering::Greater => Across::Pixels(Pc(1.0), Px(HATCHED), Anchor::End),
        _ => Across::Pixels(Pc(from), Px(HATCHED), Anchor::Start),
    };
    let own = Across::Share(Pc(from), Pc(to - from));
    is_short.then_some(least).into_iter().chain([own])
}

fn hatch(drawing: &mut Drawing, places: impl Iterator<Item = Across>) {
    let hatches = places.map(|x| Hatch {
        x,
        y: Px(0.0),
        height: Px(HEIGHT),
        title: String::new(),
    });
    let hatches: Vec<Hatch> = hatches.collect();
    if !hatches.is_empty() {
        drawing.marks.push(Mark::Hatches(hatches));
    }
}

fn is_thin(at: (f64, f64)) -> bool {
    at.1 - at.0 < THIN
}

/// `at`, or `THIN` around its middle where it is thinner.
fn seen(at: (f64, f64)) -> (f64, f64) {
    if !is_thin(at) {
        return at;
    }
    let from = (f64::midpoint(at.0, at.1) - THIN / 2.0).clamp(0.0, 1.0 - THIN);
    (from, from + THIN)
}

/// The windows that a pointer or a finger can choose.
fn wide(axis: (u64, u64), spans: &[Span]) -> impl Iterator<Item = (&Span, (f64, f64))> {
    let spans = spans.iter().map(move |span| (span, span.place(axis)));
    spans.filter(|(_, at)| (at.1 - at.0) * SMALLEST >= LEAST)
}

/// How many windows of a band have words at most, with room for `room` in all the bands, which have so many `windows`: a
/// band with fewer leaves its room to the others.
fn each(room: usize, windows: impl Iterator<Item = usize> + Clone) -> usize {
    let all = |each: &usize| -> usize { windows.clone().map(|n| n.min(*each)).sum() };
    let mut most = (0..=room).rev();
    most.find(|each| all(each) <= room).unwrap_or(0)
}

/// The words of the `most` widest windows, in the order of the band.
fn say(drawing: &mut Drawing, axis: (u64, u64), spans: &[Span], most: usize) {
    let mut wide: Vec<(&Span, (f64, f64))> = wide(axis, spans).collect();
    wide.sort_by(|(_, a), (_, b)| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
    wide.truncate(most);
    wide.sort_by_key(|(span, _)| (span.from, span.to));
    for (span, (from, to)) in wide {
        let result = span.result.map_or(NEVER, Status::as_str);
        let said = match span.method {
            Some(method) => format!("{} · {result}", method.as_str()),
            None => result.to_owned(),
        };
        let lines = [said, days_said(span.from, span.to)].map(|words| (words, String::new()));
        let tip = Tip::over(
            drawing,
            f64::midpoint(from, to),
            0.0,
            f64::MIN,
            lines.into(),
        );
        drawing.hits.push(Hit {
            x: Across::Share(Pc(from), Pc(to - from)),
            y: Px(0.0),
            height: Px(HEIGHT),
            lit: None,
            tip,
        });
    }
}

/// `22 June 2020 to 15 October 2020`, the days of the seconds from `from` up to `to`, which is not one of them.
fn days_said(from: u64, to: u64) -> String {
    let (first, last) = (day(from), day(to.saturating_sub(1)));
    if first == last {
        return fmt::day_said(first);
    }
    format!("{} to {}", fmt::day_said(first), fmt::day_said(last))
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
        index(span / step) * room <= SMALLEST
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
