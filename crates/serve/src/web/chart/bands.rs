//! Coverage bands: which windows of `created_at` the sessions of a relay asked for, and with which result.

use std::cmp::Reverse;

use askama::Template;
use bigbrotr_core::doc::{MethodCoverage, RelayCoverage, Window};
use bigbrotr_core::{Method, session::Status};

use super::axis::{Tick, index};
use super::draw::{Across, Drawing, FIELD, Form, Mark, Path, Pc, Px};
use super::hit::{self, Hit, Tip};
use super::strips::{names, strips};
use super::{Cell, Chart, Frame, Head, figure, key, no_rows, table};
use crate::web::fmt::{self, To};
use crate::web::html::Html;

/// The words of a time that no session asked for (docs/spec/web.md#relay).
const NEVER: &str = "never asked = unknown, not empty";

/// The looks of a time, from the one that says the least on. Where sessions overlap, the last of them is what is known: a
/// time that an `ok` session covers is covered, whatever another session of it ended with.
const LOOKS: [(Form, &str); 5] = [
    (&[("hatchbox", 0.0, HEIGHT)], NEVER),
    (&[("band-out", 1.0, 10.0)], "still running"),
    (&[("cell-ring", 0.75, 10.5)], "covers nothing"),
    (
        &[("cell-half", 0.5, 11.0), ("cell-halffill", 6.0, 6.0)],
        "covered up to a point",
    ),
    (&[("cell-full", 2.0, 8.0)], "ok: covered"),
];
/// The same in the title of a band, before the time of each.
const TIMES: [&str; 5] = [
    "never asked",
    "still running",
    "covers nothing",
    "covered up to a point",
    "covered",
];
const HOLE: usize = 0;
const RUNNING: usize = 1;
const NOTHING: usize = 2;
const PARTLY: usize = 3;
const COVERED: usize = 4;

const HEIGHT: f64 = 12.0;
/// The smallest band: the least width of its column in a table (`td.bandc` of the stylesheet).
const SMALLEST: f64 = 160.0;
/// The mark of a hole that no piece shows, a share of the band: 2 px of the smallest one, with 5 px more of its hatch at
/// each side, over and under a covered time, so that it reads as a hatch. The next one stands 12 px further on.
const MARK: f64 = 2.0 / SMALLEST;
const BESIDE: f64 = 5.0 / SMALLEST;
const APART: f64 = 12.0 / SMALLEST;
/// The least pixels of a piece in the smallest band: a time under one pixel gives its look to no piece of its own. Where
/// the bands are too long for their page, one under `MOST`. Never more: a longer piece draws covered months as never asked,
/// and a page over its budget says nothing wrong.
const LEAST: f64 = 1.0;
const MOST: f64 = 2.0;
/// The bytes of the words of one window under a pointer, at most.
const WORDS: usize = 300;
/// The bytes of the bands on a page that has little beside them.
const ROOM: usize = 30_000;
const DAY: u64 = 86_400;

/// The `created_at` seconds that the bands of a page stand on, `to` not included.
#[derive(Clone, Copy, Debug)]
pub struct Period {
    pub from: u64,
    pub to: u64,
    /// It ends with the last closed day: the sessions of that day ended before the day did.
    pub is_last: bool,
}

impl Period {
    fn place(&self, second: u64) -> f64 {
        let second = second.clamp(self.from, self.to);
        fmt::ratio(second - self.from, self.to - self.from)
    }
}

/// The windows of one relay, by one method or by all of them (docs/spec/api.md#res-coverage).
#[derive(Clone, Debug)]
pub struct Band<'a> {
    /// Where a chart has more than one relay.
    relay: Option<&'a str>,
    /// The one method of the band.
    method: Option<Method>,
    /// Each with the method that it is of; none for one that `ok` sessions of any method cover.
    windows: Vec<(Option<Method>, &'a Window)>,
    /// The share of the time asked for that `ok` windows cover, as the document gives it.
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
        let covered = item.covered_of_asked.unwrap_or_default();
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

    /// The seconds of `axis` that a session asked for and none covered.
    pub fn stopped(&self, axis: Period) -> u64 {
        let runs = runs(axis, &spans(axis, self));
        let asked = runs.iter().filter(|r| ![HOLE, COVERED].contains(&r.look));
        asked.map(|run| run.to - run.from).sum()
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

/// Bands on one axis, each with its method and its share beside it.
pub fn bands(frame: &Frame<'_>, axis: Period, bands: &[Band<'_>]) -> Chart {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(relay) = relay %}<span class="id">{{ relay }}</span> {% endif %}{% if let Some(method) = method %}<code>{{ method.as_str() }}</code> {% endif %}{{ covered }} of the asked time covered"#,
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
    if bands.is_empty() || axis.from >= axis.to {
        return no_rows(frame);
    }
    let drawn = drawn(frame, axis, bands, ROOM, Some(frame.id));
    let rows = bands.iter().zip(drawn.lines).map(|(band, line)| {
        let words = Words {
            relay: band.relay.map(fmt::visible),
            method: band.method,
            covered: fmt::share(band.covered),
        };
        (Html::of(&words), line)
    });
    let below = Html::of(&Below {
        from: fmt::day(day(axis.from)),
        to: fmt::day(day(axis.to)),
    });
    let body = strips(rows.collect(), drawn.years, (below, None));
    figure(drawn.key, body, drawn.numbers)
}

/// The bands without their figure, for the rows of a table that has the relay, the method and the share in its cells, in
/// `room` bytes; `None`: the page has little beside them.
pub fn band_lines(
    frame: &Frame<'_>,
    axis: Period,
    bands: &[Band<'_>],
    room: Option<usize>,
) -> Bands {
    drawn(frame, axis, bands, room.unwrap_or(ROOM), None)
}

/// `numbers`: the table of the numbers, where the page has it.
fn drawn(
    frame: &Frame<'_>,
    axis: Period,
    bands: &[Band<'_>],
    room: usize,
    numbers: Option<&str>,
) -> Bands {
    let ticks = ticks(axis);
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let many = bands.iter().any(|band| band.relay.is_some());
    let spans: Vec<Vec<Span>> = bands.iter().map(|band| spans(axis, band)).collect();
    let runs: Vec<Vec<Run>> = spans.iter().map(|spans| runs(axis, spans)).collect();
    let named = |band: &Band<'_>| {
        let name = band.relay.map(fmt::visible).unwrap_or_default();
        let parts = [frame.what, &name, band.method.map_or("", Method::as_str)];
        let parts = parts.into_iter().filter(|part| !part.is_empty());
        parts.collect::<Vec<_>>().join(" · ")
    };
    let line = |i: usize, drawing: &Drawing| {
        let what = bands.get(i).map(named).unwrap_or_default();
        drawing.drawn(numbers, (frame.id, i == 0), &what)
    };
    // a piece costs what it writes: the finest ones that the page has room for
    let mut least = LEAST;
    let (mut drawings, taken) = loop {
        let drawings = runs.iter().map(|runs| {
            let (mut drawing, looks) = draw(axis, runs, least);
            drawing.marks.push(Mark::Years {
                at: ticks.iter().map(|tick| Pc(tick.at)).collect(),
                y0: Px(-3.0),
                y1: Px(HEIGHT + 3.0),
            });
            (drawing, looks)
        });
        let drawings: Vec<(Drawing, Vec<usize>)> = drawings.collect();
        let sizes = drawings.iter().enumerate();
        let taken: usize = sizes.map(|(i, (d, _))| line(i, d).as_str().len()).sum();
        if taken <= room || least >= MOST {
            break (drawings, taken);
        }
        least *= 2.0;
    };
    let room = room.saturating_sub(taken) / WORDS;
    let said = each(room, spans.iter().map(|spans| wide(axis, spans).count()));
    for (i, ((band, spans), (drawing, _))) in bands.iter().zip(spans).zip(&mut drawings).enumerate()
    {
        let name = band.relay.map(fmt::visible).unwrap_or_default();
        say(drawing, axis, &spans, said);
        lines.push(line(i, drawing));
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
    let has = |look: &usize| drawings.iter().any(|(_, looks)| looks.contains(look));
    let looks = (HOLE..=COVERED).rev().filter(has).map(|look| LOOKS[look]);
    Bands {
        key: key(frame, looks.map(|(f, w)| (f, w.to_owned())).collect()),
        lines,
        years: names(&ticks, SMALLEST),
        numbers: table(
            frame,
            head.map(|name| Head::Words(name.to_owned())).collect(),
            rows,
        ),
    }
}

/// The look of a result. A `neg` session covers its window when it ends `ok` or when its visit ended before it: its
/// row then holds the stretch that it covers (docs/spec/data.md#sessions).
fn look(method: Option<Method>, status: Status) -> usize {
    match status {
        Status::Ok => COVERED,
        Status::Open => RUNNING,
        Status::NoCredit => PARTLY,
        status if status.covers_nothing() || method == Some(Method::Neg) => NOTHING,
        _ => PARTLY,
    }
}

/// The windows that meet the axis, and between them the times that none of them asked for, from the oldest on.
fn spans(axis: Period, band: &Band<'_>) -> Vec<Span> {
    let Period { from, to, .. } = axis;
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

impl Span {
    fn look(&self) -> usize {
        self.result.map_or(HOLE, |status| look(self.method, status))
    }

    /// Its place on the band, in shares of it.
    fn place(&self, axis: Period) -> (f64, f64) {
        (axis.place(self.from), axis.place(self.to))
    }
}

/// A time of a band in one look.
struct Run {
    look: usize,
    from: u64,
    to: u64,
}

/// The axis in times of one look, from the oldest on: each second has the look that says the most of it. The rest of the
/// last closed day is in none of them.
fn runs(axis: Period, spans: &[Span]) -> Vec<Run> {
    let ends = spans.iter().flat_map(|span| {
        let (from, to) = (span.from.max(axis.from), span.to.min(axis.to));
        [(from, true, span.look()), (to, false, span.look())]
    });
    let mut ends: Vec<(u64, bool, usize)> = ends.collect();
    ends.sort_unstable();
    let mut open = [0_usize; LOOKS.len()];
    let mut runs: Vec<Run> = Vec::new();
    let mut from = axis.from;
    for (to, is_start, look) in ends {
        if to > from {
            let look = open.iter().rposition(|n| *n > 0).unwrap_or(HOLE);
            match runs.last_mut() {
                Some(last) if last.look == look => last.to = to,
                _ => runs.push(Run { look, from, to }),
            }
            from = to;
        }
        if is_start {
            open[look] += 1;
        } else {
            open[look] -= 1;
        }
    }
    runs.pop_if(|last| {
        let is_short = last.to - last.from < DAY && 1.0 - axis.place(last.from) < MARK;
        axis.is_last && last.look == HOLE && is_short
    });
    runs
}

/// A part of a band in one look, from where to where in shares of it.
type Piece = (usize, (f64, f64));

/// Runs that a band draws as one piece, with the seconds of each look in them.
struct Part {
    times: [u64; LOOKS.len()],
    from: u64,
    to: u64,
}

impl Part {
    fn of(run: &Run) -> Part {
        let mut times = [0; LOOKS.len()];
        times[run.look] = run.to - run.from;
        Part {
            times,
            from: run.from,
            to: run.to,
        }
    }

    /// With the part that comes next.
    fn add(&mut self, next: &Part) {
        self.to = next.to;
        for (time, more) in self.times.iter_mut().zip(next.times) {
            *time += more;
        }
    }

    /// The look that holds the most of the time; of two with the same time the one that says less.
    fn look(&self) -> usize {
        let times = self.times.iter().enumerate();
        let most = times.max_by_key(|(look, time)| (**time, Reverse(*look)));
        most.map_or(HOLE, |(look, _)| look)
    }
}

/// The pieces of a band. A time that is `least` pixels wide in the smallest band stands for itself. The shorter ones beside
/// each other are joined into pieces of that width, in the look that holds the most of their time, and what is left of them
/// goes to the piece before: a second is never drawn as a month.
fn pieces(axis: Period, runs: &[Run], least: f64) -> Vec<Piece> {
    let is_short = |part: &Part| (axis.place(part.to) - axis.place(part.from)) * SMALLEST < least;
    let mut short: Vec<Part> = Vec::new();
    for next in runs.iter().map(Part::of) {
        match short.last_mut() {
            Some(last) if is_short(last) && is_short(&next) => last.add(&next),
            _ => short.push(next),
        }
    }
    let mut parts: Vec<Part> = Vec::new();
    for next in short {
        match parts.last_mut() {
            Some(last) if is_short(last) || is_short(&next) => last.add(&next),
            _ => parts.push(next),
        }
    }
    let same = parts.chunk_by(|a, b| a.look() == b.look());
    let piece = |same: &[Part]| {
        let (first, last) = (same.first()?, same.last()?);
        let at = (axis.place(first.from), axis.place(last.to));
        Some((first.look(), at))
    };
    let mut pieces: Vec<Piece> = same.filter_map(piece).collect();
    // over the rest of the last day too
    if let Some((_, at)) = pieces.last_mut() {
        at.1 = 1.0;
    }
    pieces
}

/// The marks of the holes that no piece shows in the width of a mark, from the left to the right: a hole warns, however
/// short it is. The longest ones, each with some room around it, so that many of them do not make a hole of the band.
fn holes(axis: Period, runs: &[Run], pieces: &[Piece], least: f64) -> Vec<(f64, f64)> {
    let is_shown = |at: f64| {
        let piece = pieces.iter().find(|(_, (_, to))| at < *to);
        piece.is_some_and(|(look, (from, to))| *look == HOLE && to - from >= MARK)
    };
    let lost = runs.iter().filter(|run| run.look == HOLE);
    let lost = lost.map(|run| (axis.place(run.from), axis.place(run.to)));
    let mut lost: Vec<(f64, f64)> = lost
        .filter(|(from, to)| !is_shown(f64::midpoint(*from, *to)))
        .collect();
    lost.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
    let mut marks: Vec<(f64, f64)> = Vec::new();
    let mut room = 1.0;
    for (from, to) in lost {
        let wide = (to - from).max(MARK);
        let from = (f64::midpoint(from, to) - wide / 2.0).clamp(0.0, 1.0 - wide);
        let at = (from, from + wide);
        let is_apart = |m: &(f64, f64)| at.0 >= m.1 + APART || at.1 + APART <= m.0;
        if room > 0.0 && marks.iter().all(is_apart) {
            marks.push(at);
            // fewer of them where the pieces are longer
            room -= APART * least;
        }
    }
    marks.sort_by(|a, b| a.0.total_cmp(&b.0));
    marks
}

/// `at` without the `holes`, which stand from the left to the right.
fn without(at: (f64, f64), holes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut from = at.0;
    let mut left = Vec::new();
    for hole in holes.iter().filter(|hole| hole.0 < at.1 && at.0 < hole.1) {
        if hole.0 > from {
            left.push((from, hole.0));
        }
        from = from.max(hole.1);
    }
    if from < at.1 {
        left.push((from, at.1));
    }
    // a path would write no width
    left.retain(|(from, to)| (from * FIELD).round() < (to * FIELD).round());
    left
}

/// One hatch lies under the whole band. What was asked stands over it on the ground of the page, so that a hole is where
/// nothing stands, and each look is one path. The title has the time of each look, also of what is too short to see. With
/// the drawing go the looks that are in it.
fn draw(axis: Period, runs: &[Run], least: f64) -> (Drawing, Vec<usize>) {
    let mut drawing = Drawing::bare("ch-band", SMALLEST, HEIGHT);
    let pieces = pieces(axis, runs, least);
    let holes = holes(axis, runs, &pieces, least);
    let mut paths: Vec<Path> = Vec::new();
    let mut looks: Vec<usize> = pieces.iter().map(|(look, _)| *look).collect();
    looks.extend(holes.first().map(|_| HOLE));
    if looks.contains(&HOLE) {
        drawing.marks.push(Mark::Rect {
            x: Across::Share(Pc(0.0), Pc(1.0)),
            y: Px(0.0),
            height: Px(HEIGHT),
            class: "hatchbox",
        });
        let wide = holes.iter().map(|(from, to)| (from - BESIDE, to + BESIDE));
        let wide: Vec<(f64, f64)> = wide.collect();
        let mut ground: Vec<(f64, f64)> = Vec::new();
        for (look, at) in pieces.iter().filter(|(look, _)| *look != HOLE) {
            let holes = if *look == COVERED { &wide } else { &holes };
            for at in without(*at, holes) {
                match ground.last_mut() {
                    Some(last) if last.1 >= at.0 => last.1 = at.1,
                    _ => ground.push(at),
                }
            }
        }
        let d = ground.into_iter().map(|at| block(at, (0.0, HEIGHT)));
        paths.push(Path::line("plate".to_owned(), d.collect()));
    }
    for (look, (form, _)) in LOOKS.iter().enumerate().filter(|(look, _)| *look != HOLE) {
        let own = pieces.iter().filter(|(of, _)| *of == look);
        let places: Vec<_> = own.flat_map(|(_, at)| without(*at, &holes)).collect();
        paths.extend(form.iter().map(|(class, top, height)| {
            let d = places.iter().map(|at| block(*at, (*top, top + height)));
            Path::line((*class).to_owned(), d.collect())
        }));
    }
    drawing.push_paths((0.0, HEIGHT), paths);
    let time = |look: usize| -> u64 {
        let own = runs.iter().filter(|run| run.look == look);
        own.map(|run| run.to - run.from).sum()
    };
    let times = (HOLE..=COVERED).rev().map(|look| (TIMES[look], time(look)));
    let times = times.filter(|(_, time)| *time > 0);
    let times = times.map(|(words, time)| format!("{words}: {}", fmt::lasted(time)));
    drawing.title = times.collect::<Vec<_>>().join(" · ");
    (drawing, looks)
}

/// `at` as a box of a path, from the pixel `top` of the band to `floor`.
fn block(at: (f64, f64), (top, floor): (f64, f64)) -> String {
    let [from, to, top, floor] =
        [at.0, at.1, top / HEIGHT, floor / HEIGHT].map(|v| (v * FIELD).round());
    format!("M{from} {floor}V{top}H{to}V{floor}Z")
}

/// The windows that a pointer or a finger can choose.
fn wide(axis: Period, spans: &[Span]) -> impl Iterator<Item = (&Span, (f64, f64))> {
    let spans = spans.iter().map(move |span| (span, span.place(axis)));
    spans.filter(|(_, at)| (at.1 - at.0) * SMALLEST >= hit::LEAST)
}

/// How many windows of a band have words at most, with room for `room` in all the bands, which have so many `windows`: a
/// band with fewer leaves its room to the others.
fn each(room: usize, windows: impl Iterator<Item = usize> + Clone) -> usize {
    let all = |each: &usize| -> usize { windows.clone().map(|n| n.min(*each)).sum() };
    let mut most = (0..=room).rev();
    most.find(|each| all(each) <= room).unwrap_or(0)
}

/// The words of the `most` widest windows, in the order of the band.
fn say(drawing: &mut Drawing, axis: Period, spans: &[Span], most: usize) {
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
fn ticks(axis: Period) -> Vec<Tick> {
    let months = |second: u64| {
        let (year, month, _) = fmt::civil(day(second));
        year * 12 + month - 1
    };
    let (first, last) = (months(axis.from), months(axis.to));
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
        (start >= axis.from && start < axis.to).then(|| Tick {
            at: axis.place(start),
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
