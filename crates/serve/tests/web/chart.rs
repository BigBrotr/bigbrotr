use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::process::Command;

use axum::routing::get as on_get;
use bigbrotr_core::Method;
use bigbrotr_core::doc::{MissingWord, Window};
use bigbrotr_core::session::Status;

use bigbrotr_serve::http::{Pages, Routes};
use bigbrotr_serve::web::chart::{
    self, Arrival, Axis, Band, Chart, Compared, Cover, Curve, Day, Frame, Health, Looks, Part,
    PartOf, Period, Plot, Rank, Ranking, Rest, Series, Share, Spread, Tables, Then, Value, Whole,
    band_lines, meter_bar, sparklines,
};
use bigbrotr_serve::web::{Html, fmt};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value as Json;

use crate::common::{bare, get, start};
use crate::markup::{Tag, tags};

const TOP: f64 = 24.0;

/// Each chart with its numbers behind it, as one text: a page has them in two places.
macro_rules! with_numbers {
    ($($chart:ident($($name:ident: $of:ty),*);)*) => {$(
        fn $chart($($name: $of),*) -> String {
            let drawn = chart::$chart($($name),*);
            format!("{}{}", drawn.figure.as_str(), drawn.numbers.as_str())
        }
    )*};
}

with_numbers! {
    bands(frame: &Frame<'_>, axis: Period, of: &[Band<'_>]);
    columns(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]);
    cumulative(frame: &Frame<'_>, cover: &Cover<'_>);
    health_strip(frame: &Frame<'_>, first: i64, n: usize, relays: &[Health<'_>]);
    meter(frame: &Frame<'_>, parts: &[Part]);
    multiples(frame: &Frame<'_>, plot: &Plot<'_>, of: &[Series<'_>]);
    ranked(frame: &Frame<'_>, ranking: &Ranking<'_>, rows: &[Rank<'_>]);
    series(frame: &Frame<'_>, plot: &Plot<'_>, lines: &[Series<'_>]);
    small(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]);
}

/// A stack of things side by side, with its numbers.
fn stacked(frame: &Frame<'_>, plot: &Plot<'_>, parts: &[Series<'_>]) -> String {
    let drawn = chart::stacked(frame, plot, parts, Looks::Data);
    format!("{}{}", drawn.figure.as_str(), drawn.numbers.as_str())
}

/// The timeline of a page that read every sighting, with its numbers.
fn timeline(frame: &Frame<'_>, created_at: u64, sightings: &[Arrival<'_>]) -> String {
    let drawn = chart::timeline(frame, created_at, sightings, Rest::default());
    format!("{}{}", drawn.figure.as_str(), drawn.numbers.as_str())
}

/// What a drawing says in its attributes.
impl Tag {
    /// The padding of a drawing on one side, `pl-` or `pr-`: a class of the stylesheet for each.
    pub(crate) fn padding(&self, side: &str) -> u32 {
        let mut classes = self.get("class").unwrap_or_default().split(' ');
        classes
            .find_map(|c| c.strip_prefix(side))
            .map_or(0, |v| v.parse().unwrap())
    }

    /// The width of a drawing in a box of `width` pixels: one of a few columns has a width of its own.
    pub(crate) fn wide(&self, width: f64) -> f64 {
        match self.get("width") {
            Some(own) if !own.ends_with('%') => width.min(self.px("width")),
            _ => width,
        }
    }

    /// A length in pixels.
    pub(crate) fn px(&self, name: &str) -> f64 {
        self.get(name).map_or(0.0, |v| {
            v.parse().unwrap_or_else(|e| panic!("{name}={v}: {e}"))
        })
    }
}

fn frame(id: &str) -> Frame<'_> {
    Frame {
        id,
        what: "Events per insert day",
        is_narrow: false,
    }
}

fn days(first: i64) -> Plot<'static> {
    Plot {
        x: Axis::Days { first },
        period: "Insert day",
        unit: "events",
    }
}

fn whole(values: &[f64]) -> Vec<Value> {
    values.iter().map(|v| Value::Whole(*v)).collect()
}

fn one(name: &str, values: Vec<Value>) -> Series<'_> {
    Series { name, values }
}

/// A mark that states a value or a gap: its class, and its points in pixels of a box.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mark {
    pub(crate) class: String,
    at: Vec<(f64, f64)>,
    /// What the chart says of it under a pointer: the words of the target that covers its middle.
    title: String,
}

/// A place along a plot of `plot` pixels.
fn along(tag: &Tag, name: &str, plot: f64) -> f64 {
    let value = tag.get(name).unwrap_or("0");
    match value.strip_suffix('%') {
        Some(share) => share.parse::<f64>().unwrap() / 100.0 * plot,
        None => value.parse().unwrap(),
    }
}

/// The pixels that a mark is moved by.
fn moved(tag: &Tag) -> f64 {
    let by = tag.get("transform").map(|t| {
        let by = t.strip_prefix("translate(").unwrap();
        by.strip_suffix(" 0)").unwrap().parse().unwrap()
    });
    by.unwrap_or(0.0)
}

/// The points of a path, one list for each piece: those of its `M` and `L`, or two corners of a box, the first and the
/// last in both directions, as a `rect` has them.
fn pieces(d: &str) -> Vec<Vec<(f64, f64)>> {
    d.split('M')
        .skip(1)
        .map(|piece| {
            if piece.contains('V') {
                let at: Vec<f64> = piece
                    .split([' ', 'V', 'H', 'Z'])
                    .filter_map(|v| v.parse().ok())
                    .collect();
                let [from, floor, top, to, end] = at[..] else {
                    panic!("no box: {piece}")
                };
                // a counted 0 has no height
                assert!(floor == end && top <= floor && from < to, "{piece}");
                return vec![(from, top), (to, floor)];
            }
            piece
                .trim_matches([' ', 'Z'])
                .split(" L")
                .map(|p| {
                    let (x, y) = p.split_once(' ').unwrap();
                    (x.parse().unwrap(), y.parse().unwrap())
                })
                .collect()
        })
        .collect()
}

/// What a drawing has under a pointer: the target, the box of its words and where that stands, and the words, each piece
/// after a ` · `.
pub(crate) struct Hit<'a> {
    target: &'a Tag,
    tip: &'a Tag,
    plate: &'a Tag,
    pub(crate) words: String,
}

/// The targets of the first drawing of `tags` that has some.
fn hits(tags: &[Tag]) -> Vec<Hit<'_>> {
    let Some(from) = tags.iter().position(|t| t.name == "g" && t.is("hits")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut rest = tags[from + 1..].iter();
    // the group of a target, or the end of all
    while rest.next().is_some_and(|t| t.name == "g") {
        let hit: Vec<&Tag> = rest.by_ref().take_while(|t| t.name != "/g").collect();
        let tip = hit.iter().position(|t| t.name == "svg").unwrap();
        let words = hit[tip..]
            .iter()
            .filter(|t| ["text", "tspan"].contains(&t.name.as_str()));
        let words: Vec<&str> = words.map(|t| t.text.as_str()).collect();
        out.push(Hit {
            target: hit[0],
            tip: hit[tip],
            plate: hit[tip + 1],
            words: words.join(" · "),
        });
    }
    out
}

/// The words under a pointer of every drawing of `tags`.
pub(crate) fn under_a_pointer(tags: &[Tag]) -> Vec<String> {
    let drawings = svgs(tags).into_iter().flat_map(hits);
    drawings.map(|hit| hit.words).collect()
}

/// A target: from where to where, and its words.
struct Target {
    from: f64,
    to: f64,
    words: String,
}

/// The lines, bars, hatches and dots of the SVGs of a figure that `form` names (`chart-w`, `chart-n`; empty: a bare
/// SVG) as a browser places them in a box `width` pixels wide.
pub(crate) fn marks(tags: &[Tag], form: &str, width: f64) -> Vec<Mark> {
    let from = tags
        .iter()
        .position(|t| form.is_empty() || t.is(form))
        .unwrap();
    let mut out = Vec::new();
    // each open SVG: the plot in pixels, its first pixels, its scale
    let mut open: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
    let (mut skipped, mut group) = (false, "");
    // the groups that are open inside those of the targets, and the first mark of this drawing
    let (mut inside, mut first) = (0, 0);
    let mut targets: Vec<Target> = Vec::new();
    for (i, tag) in tags.iter().enumerate().skip(from) {
        let title = || match tags.get(i + 1) {
            Some(t) if t.name == "title" => t.text.clone(),
            _ => String::new(),
        };
        // a mark in a group has the class of the group
        let class = tag.get("class").unwrap_or(group).to_owned();
        match tag.name.as_str() {
            "/div" | "/figure" if open.is_empty() => break,
            "g" if tag.is("hits") => {
                let (plot, ..) = *open.last().unwrap();
                targets.extend(hits(&tags[i..]).into_iter().map(|hit| {
                    let from = along(hit.target, "x", plot) + moved(hit.target);
                    Target {
                        from,
                        to: from + along(hit.target, "width", plot),
                        words: hit.words,
                    }
                }));
                inside = 1;
            }
            "g" if inside > 0 => inside += 1,
            "/g" if inside > 0 => inside -= 1,
            _ if inside > 0 => {}
            "g" => group = tag.get("class").unwrap(),
            "/g" => group = "",
            "defs" => skipped = true,
            "/defs" => skipped = false,
            "svg" => {
                let place = match open.last() {
                    None => {
                        let padding = |side: &str| {
                            class
                                .split(' ')
                                .find_map(|c| c.strip_prefix(side))
                                .map_or(0.0, |v| v.parse().unwrap())
                        };
                        let plot = match tag.get("viewbox") {
                            Some(_) => tag.px("width"),
                            None => tag.wide(width) - padding("pl-") - padding("pr-"),
                        };
                        (plot, 0.0, 0.0, 1.0, 1.0)
                    }
                    Some((plot, ..)) => {
                        let (x, y) = (along(tag, "x", *plot), tag.px("y"));
                        match tag.get("viewbox") {
                            None => (*plot, x, y, 1.0, 1.0),
                            Some(view) => {
                                let view: Vec<f64> =
                                    view.split(' ').map(|v| v.parse().unwrap()).collect();
                                let across = along(tag, "width", *plot);
                                (*plot, x, y, across / view[2], tag.px("height") / view[3])
                            }
                        }
                    }
                };
                open.push(place);
            }
            "/svg" => {
                open.pop();
                if open.is_empty() {
                    said_by(&mut out[first..], &targets);
                    targets.clear();
                    first = out.len();
                }
            }
            "rect" | "path" | "circle" if !skipped => {
                let (plot, x0, y0, sx, sy) = *open.last().unwrap();
                let at = |x: f64, y: f64| (x0 + x * sx, y0 + y * sy);
                if tag.name == "path" {
                    out.extend(pieces(tag.get("d").unwrap()).into_iter().map(|piece| Mark {
                        class: class.clone(),
                        at: piece.into_iter().map(|(x, y)| at(x, y)).collect(),
                        title: title(),
                    }));
                    continue;
                }
                let at = if tag.name == "circle" {
                    vec![at(tag.px("cx"), tag.px("cy"))]
                } else {
                    let (x, w) = (
                        along(tag, "x", plot) + moved(tag),
                        along(tag, "width", plot),
                    );
                    vec![
                        at(x, tag.px("y")),
                        at(x + w, tag.px("y") + tag.px("height")),
                    ]
                };
                out.push(Mark {
                    class,
                    at,
                    title: title(),
                });
            }
            _ => {}
        }
    }
    out
}

/// Gives each mark with no title the words of the target over its middle.
fn said_by(marks: &mut [Mark], targets: &[Target]) {
    for mark in marks.iter_mut().filter(|m| m.title.is_empty()) {
        let (from, to) = (mark.at[0].0, mark.at[mark.at.len() - 1].0);
        let middle = f64::midpoint(from, to);
        let over = targets
            .iter()
            .filter(|t| t.from <= middle && middle <= t.to);
        // where targets cover one another, as the windows of a session do, the one of the size of the mark
        let apart = |t: &&Target| (t.from - from).abs() + (t.to - to).abs();
        let target = over.min_by(|a, b| apart(a).total_cmp(&apart(b)));
        mark.title = target.map_or(String::new(), |t| t.words.clone());
    }
}

/// The parts of the meter of `form` as the stylesheet lays them out in a box `width` pixels wide: 1 px apart, each as
/// wide as its share (`flex: <thousandths> 1 0`) and at least 6 px, a hatched one 10 px.
fn parts(tags: &[Tag], form: &str, width: f64) -> Vec<Mark> {
    let from = tags
        .iter()
        .position(|t| form.is_empty() || t.is(form))
        .unwrap();
    let boxes: Vec<&Tag> = tags[from..]
        .iter()
        .skip_while(|t| !t.is("meter"))
        .skip(1)
        .take_while(|t| t.name != "/div")
        .filter(|t| t.name == "i")
        .collect();
    let share = |tag: &Tag| {
        tag.get("class")
            .unwrap()
            .split(' ')
            .fold(0.0, |sum, class| {
                let digit =
                    |name: &str| class.strip_prefix(name).map(|d| d.parse::<f64>().unwrap());
                sum + digit("mh-").unwrap_or_default() * 100.0
                    + digit("mt-").unwrap_or_default() * 10.0
                    + digit("mu-").unwrap_or_default()
            })
    };
    let least = |tag: &Tag| if tag.is("unknown") { 10.0 } else { 6.0 };
    let gaps = f64::from(u32::try_from(boxes.len()).unwrap()) - 1.0;
    let mut held = vec![false; boxes.len()];
    let widths = loop {
        let sum = |of: &dyn Fn(&Tag) -> f64, which: bool| -> f64 {
            boxes
                .iter()
                .zip(&held)
                .filter(|(_, h)| **h == which)
                .map(|(t, _)| of(t))
                .sum()
        };
        let free = width - gaps - sum(&least, true);
        let grown = sum(&share, false);
        let widths: Vec<f64> = boxes
            .iter()
            .zip(&held)
            .map(|(t, h)| {
                if *h {
                    least(t)
                } else {
                    share(t) / grown * free
                }
            })
            .collect();
        let short: Vec<bool> = boxes
            .iter()
            .zip(&widths)
            .map(|(t, w)| *w < least(t))
            .collect();
        if !short.contains(&true) {
            break widths;
        }
        for (h, s) in held.iter_mut().zip(short) {
            *h |= s;
        }
    };
    let mut x = 0.0;
    boxes
        .iter()
        .zip(widths)
        .map(|(tag, w)| {
            let mark = Mark {
                class: tag
                    .get("class")
                    .unwrap()
                    .split(' ')
                    .next()
                    .unwrap()
                    .to_owned(),
                at: vec![(x, 0.0), (x + w, 8.0)],
                title: tag.get("title").unwrap().to_owned(),
            };
            x += w + 1.0;
            mark
        })
        .collect()
}

/// The body rows of "The numbers", each cell as its text.
fn table(tags: &[Tag]) -> Vec<Vec<String>> {
    let from = tags.iter().position(|t| t.is("chart-nums")).unwrap();
    let mut rows: Vec<Vec<String>> = Vec::new();
    // a cell of several rows, and the rows below that it is of too
    let mut spans: (String, usize) = Default::default();
    for tag in tags[from..]
        .iter()
        .skip_while(|t| t.name != "tbody")
        .take_while(|t| t.name != "/tbody")
    {
        match tag.name.as_str() {
            "tr" if spans.1 > 0 => {
                spans.1 -= 1;
                rows.push(vec![spans.0.clone()]);
            }
            "tr" => rows.push(Vec::new()),
            "td" => {
                if let Some(rows) = tag.get("rowspan") {
                    spans = (tag.text.clone(), rows.parse::<usize>().unwrap() - 1);
                }
                rows.last_mut().unwrap().push(tag.text.clone());
            }
            "tbody" | "/tr" | "/td" => {}
            _ => rows
                .last_mut()
                .unwrap()
                .last_mut()
                .unwrap()
                .push_str(&tag.text),
        }
    }
    rows
}

/// What the key of a figure says: the class of the mark in each of its boxes, and the words.
fn key(tags: &[Tag]) -> Vec<(String, String)> {
    let parts = tags.iter().enumerate().filter(|(_, t)| t.is("kp"));
    parts
        .map(|(i, _)| {
            let mut part = tags[i..].iter();
            let form = part.find(|t| ["rect", "circle"].contains(&&*t.name));
            let form = form.unwrap();
            let words = part.find(|t| t.name == "/svg").unwrap();
            (form.get("class").unwrap().to_owned(), words.text.clone())
        })
        .collect()
}

fn pairs_of(given: &[(&str, &str)]) -> Vec<(String, String)> {
    let given = given.iter();
    given
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn number(text: &str) -> f64 {
    let digits: String = text
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    digits.parse().unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn near(a: f64, b: f64, by: f64) -> bool {
    (a - b).abs() <= by
}

// Property: the table of each form holds the values that its marks draw, in both boxes: a bar by its height, a line by
// its place, a part by its width, and a period with no value has its words in the table and no mark.
// Source of truth: the numbers of the table, against the geometry of the SVG as a browser places it.
#[test]
fn table_twin_equals_marks() {
    let given = [
        3_941_206.0,
        0.0,
        9_508_821.0,
        1.0,
        10_425_010.0,
        24.5,
        7_000_000.0,
    ];
    let mut values = whole(&given);
    values.insert(3, Value::None("not recorded"));
    values.insert(5, Value::None("not recorded"));
    values.insert(7, Value::Low(5_000_000.0));
    values.push(Value::Part(
        3_712_408.0,
        PartOf::Running("until 09:14 UTC".to_owned()),
    ));
    let n = 11.0;

    // columns: each height is its value on one scale
    let found = tags(columns(&frame("c"), &days(20_785), &values).as_str());
    let rows = table(&found);
    assert_eq!(rows.len(), 11);
    for gap in [&rows[3], &rows[5]] {
        assert!(gap[1] == "not recorded" && gap.len() == 2, "{gap:?}");
    }
    assert_eq!(rows[7][2], "low coverage");
    assert_eq!(rows[10], ["2026-12-08", "3,712,408", "until 09:14 UTC"]);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let mut bars = marks(&found, form, width);
        assert_eq!(bars.len(), 9, "{form}");
        // the whole ones are one path, after the others
        bars.sort_by(|a, b| a.at[0].0.total_cmp(&b.at[0].0));
        let floor = bars[0].at[1].1;
        let unit = (floor - bars.iter().map(|b| b.at[0].1).fold(f64::MAX, f64::min)) / 10_425_010.0;
        for (bar, row) in bars.iter().zip(rows.iter().filter(|r| r.len() == 3)) {
            let height = floor - bar.at[0].1;
            let value = number(&row[1]);
            let drawn = if value == 0.0 {
                0.0
            } else {
                (value * unit).max(1.0)
            };
            assert!(
                near(height, drawn, 0.6),
                "{form} {row:?}: {height} for {drawn}"
            );
            assert!(near(bar.at[1].1, floor, 0.02));
            assert!(
                bar.title
                    .starts_with(&format!("{} · {}", said_day(&row[0]), row[1])),
                "{}",
                bar.title
            );
        }
    }

    // a line: each point is at the middle of its day, and as high as its value, that of the low day over its hatched band
    let lines = [Series {
        name: "seen",
        values: values.clone(),
    }];
    let found = tags(series(&frame("s"), &days(20_785), &lines).as_str());
    let rows = table(&found);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let line: Vec<(f64, f64)> = marks
            .iter()
            .filter(|m| m.class.starts_with("line") && !m.class.contains("alone"))
            .flat_map(|m| m.at.clone())
            .collect();
        let area = marks.iter().find(|m| m.class.starts_with("area")).unwrap();
        let floor = area.at[0].1;
        let low = marks.iter().filter(|m| m.class == "hatchbox lowband");
        let [low] = low.collect::<Vec<_>>()[..] else {
            panic!("one band: {marks:?}")
        };
        let ring = marks.iter().find(|m| m.class.contains("band-out"));
        let ring = ring.unwrap();
        // the day alone between two gaps goes to itself, wider than the line
        let alone = marks.iter().find(|m| m.class.contains("alone")).unwrap();
        let unit = (floor - line.iter().map(|p| p.1).fold(f64::MAX, f64::min)) / 10_425_010.0;
        let svg = &svgs(of_form(&found, form))[0][0];
        let plot = svg.wide(width) - f64::from(svg.padding("pl-") + svg.padding("pr-"));
        let mut points = line.iter();
        for (k, row) in rows.iter().enumerate().filter(|(_, r)| r.len() == 3) {
            let k = f64::from(u32::try_from(k).unwrap());
            let value = number(&row[1]);
            let (x, y) = match row[2].as_str() {
                "" if (k - 4.0).abs() < 0.5 => alone.at[0],
                "" | "low coverage" => *points.next().unwrap(),
                // the day that runs is a ring beside the line
                _ => ring.at[0],
            };
            assert!(near(x, (k + 0.5) / n * plot, 0.02), "{form} {row:?}: {x}");
            assert!(near(floor - y, value * unit, 0.02), "{form} {row:?}: {y}");
        }
        assert!(points.next().is_none());
        let [from, to] = [7.0, 8.0].map(|day| day / n * plot);
        assert!(
            near(low.at[0].0, from, 0.02) && near(low.at[1].0, to, 0.02),
            "{low:?}"
        );
        assert!(near(low.at[0].1, TOP, 0.02) && near(low.at[1].1, floor, 0.02));
    }

    // sparklines: one table for all, a column for each
    let spark = sparklines(
        &frame("p"),
        &days(20_785),
        &[one("a", values.clone()), one("b", whole(&[0.5; 11]))],
    );
    let rows = table(&tags(spark.numbers.as_str()));
    let marks = marks(&tags(spark.lines[0].as_str()), "", 112.0);
    let mut line = marks
        .iter()
        .filter(|m| m.class.starts_with("line"))
        .flat_map(|m| m.at.clone())
        .collect::<Vec<_>>();
    line.dedup();
    let unit = (20.0 - line.iter().map(|p| p.1).fold(f64::MAX, f64::min)) / 10_425_010.0;
    let drawn: Vec<&Vec<String>> = rows
        .iter()
        .filter(|r| r[1] != "not recorded" && r[3] != "until 09:14 UTC")
        .collect();
    assert_eq!(line.len(), drawn.len());
    // the day that runs is a ring at its value, and no point of the line
    let ring = marks.iter().find(|m| m.class.contains("band-out"));
    let runs = number(&rows[10][1]) * unit;
    assert!(near(20.0 - ring.unwrap().at[0].1, runs, 0.02), "{runs}");
    for ((_, y), row) in line.iter().zip(drawn) {
        assert!(near(20.0 - y, number(&row[1]) * unit, 0.02), "{row:?}: {y}");
        assert_eq!(row[2], "0.5");
    }
    // the day of low coverage has a hatched band under the line, over the whole height, and says so
    let low: Vec<&Mark> = marks
        .iter()
        .filter(|m| m.class == "hatchbox lowband")
        .collect();
    let flagged: Vec<&Vec<String>> = rows.iter().filter(|r| r[3] == "low coverage").collect();
    assert_eq!((low.len(), flagged.len()), (1, 1));
    let (low, flagged) = (low[0], flagged[0]);
    let middle = (low.at[0].0 + low.at[1].0) / 2.0;
    assert!(
        near(middle, line[5].0, 1.0) && low.at[1].1 - low.at[0].1 > 18.0,
        "{low:?}"
    );
    assert_eq!(low.title, format!("low coverage · {}", flagged[0]));

    // the meter: a width for each count
    let given = [
        Part {
            share: Share::Yes,
            name: "covered",
            count: 1294,
        },
        Part {
            share: Share::Partly,
            name: "partly",
            count: 92,
        },
        Part {
            share: Share::Unknown,
            name: "refused",
            count: 96,
        },
        Part {
            share: Share::No,
            name: "absent",
            count: 0,
        },
    ];
    let found = tags(meter(&frame("m"), &given).as_str());
    let rows = table(&found);
    assert_eq!(rows.len(), 4);
    let drawn = parts(&found, "chart-w", 720.0);
    for (part, row) in drawn.iter().zip(&rows) {
        assert_eq!(part.title, format!("{} {}", row[0], row[1]));
        let share = number(&row[1]) / 1482.0;
        assert!(
            near(part.at[1].0 - part.at[0].0, share * 718.0, 0.5),
            "{row:?}"
        );
        assert!(near(number(&row[2]), share * 100.0, 0.05), "{row:?}");
    }
    assert_eq!(
        (drawn.len(), rows[3][1].as_str(), rows[3][2].as_str()),
        (3, "0", "0\u{a0}%")
    );
    for (name, twins) in twins().into_iter().chain(health_twins()) {
        assert!(!twins.is_empty(), "{name}");
        for (row, mark) in twins {
            assert_eq!(row, mark, "{name}");
        }
    }
}

/// `2026-12-07` as a chart says it: "7 December 2026"; `2026-12` is "December 2026".
fn said_day(text: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut parts = text.split('-').map(|n| n.parse::<usize>().unwrap());
    let (year, month) = (parts.next().unwrap(), MONTHS[parts.next().unwrap() - 1]);
    match parts.next() {
        Some(day) => format!("{day} {month} {year}"),
        None => format!("{month} {year}"),
    }
}

/// `2025-02-28`, the day before `2025-03-01`.
fn day_before(day: &str) -> String {
    let days = bigbrotr_core::time::Date::parse_day(day).unwrap().days();
    bigbrotr_core::time::created_day(u64::try_from(days - 1).unwrap() * DAY)
}

/// `tags` without the targets: what a reader sees before a pointer is on the chart.
fn at_rest(tags: Vec<Tag>) -> Vec<Tag> {
    let mut open = 0;
    let mut out = Vec::new();
    for tag in tags {
        match tag.name.as_str() {
            "g" if open > 0 || tag.is("hits") => open += 1,
            "/g" if open > 0 => open -= 1,
            _ if open > 0 => {}
            _ => out.push(tag),
        }
    }
    out
}

/// The words of each target of `form`.
fn targets(html: &str, form: &str) -> Vec<String> {
    let found = tags(html);
    under_a_pointer(of_form(&found, form))
}

/// The tags of one form of a figure.
fn of_form<'a>(tags: &'a [Tag], form: &str) -> &'a [Tag] {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    let ends = |t: &Tag| t.name == "/figure" || (t.is("chart-n") && form != "chart-n");
    let end = tags[from..].iter().position(ends).unwrap();
    &tags[from..from + end]
}

/// For the forms with a target for each row, what the row of the numbers says and what the target says, in one form of
/// words.
fn twins() -> Vec<(&'static str, Vec<(String, String)>)> {
    let pairs = |html: &str, form: &str, of: &dyn Fn(&[String]) -> Vec<String>| {
        compared(html, targets(html, form), of)
    };
    let bands = pairs(&year_of_bands(), "strips", &|row| {
        let [first, end] = [&row[1], &row[2]].map(|at| &at[..10]);
        vec![format!(
            "{} · {} · {} to {}",
            row[0],
            row[3],
            said_day(first),
            said_day(&day_before(end))
        )]
    });

    let values = vec![
        Value::Whole(5_000.0),
        Value::Whole(0.0),
        Value::None("not recorded"),
        Value::Low(3_000.0),
        Value::Part(2_000.0, PartOf::Running("until 09:14 UTC".to_owned())),
    ];
    let two = [one("a", values), one("b", whole(&[7.0; 5]))];
    let note = |row: &[String]| match row.last().unwrap().as_str() {
        "" => String::new(),
        note => format!(" · {note}"),
    };
    let of_one = |row: &[String]| match row {
        [month, why] => vec![format!("{} · {why}", said_day(month))],
        _ => vec![format!("{} · {}{}", said_day(&row[0]), row[1], note(row))],
    };
    let of_tile = small(&frame("t"), &months(), &two[0].values);
    let of_tile = pairs(&of_tile, "chart", &of_one);
    let several = multiples(&frame("m"), &months(), &two[..1]);
    let several = pairs(&several, "ch-mults", &of_one);
    let stack = stacked(&frame("s"), &months(), &two);
    let stack = pairs(&stack, "chart-w", &|row| {
        let month = said_day(&row[0]);
        vec![match row {
            [_, why] => format!("{month} · {why}"),
            [_, a, b, all, ..] => format!("{month} · a · {a} · b · {b} · All · {all}{}", note(row)),
            _ => panic!("{row:?}"),
        }]
    });

    // the curve has no title at each step: its corners are the points of the rows
    let points = cover(300, &[(1.0, 0.2), (300.0, 1.0)]);
    let html = curve(&points);
    let found = tags(html.as_str());
    let place = |x: f64, share: f64| format!("{x:.3} {share:.1}");
    let line = marks(&found, "chart-w", 1_000.0 + 60.0);
    let line = &line.iter().find(|m| m.class == "line c-ink").unwrap().at;
    let corners = line[1..].iter().step_by(2);
    let corners = corners.map(|(x, y)| place(x / line[line.len() - 1].0, (188.0 - y) / 1.6));
    let rows = table(&found);
    let rows = rows.iter().map(|row| {
        let rank = number(&row[0]).ln() / 300_f64.ln();
        place(rank, number(&row[1]))
    });
    let curve = rows.zip(corners).collect();
    vec![
        ("bands", bands),
        ("small", of_tile),
        ("multiples", several),
        ("stacked", stack),
        ("cumulative", curve),
    ]
}

/// The rows of the numbers in the words of their marks, against `marks`: a row with no mark has none, and a mark with no
/// row is one too many.
fn compared(
    html: &str,
    mut marks: Vec<String>,
    of: &dyn Fn(&[String]) -> Vec<String>,
) -> Vec<(String, String)> {
    let rows = table(&tags(html));
    let mut rows: Vec<String> = rows.iter().flat_map(|row| of(row)).collect();
    rows.sort();
    marks.sort();
    let longest = rows.len().max(marks.len());
    rows.resize(longest, "no row".to_owned());
    marks.resize(longest, "no mark".to_owned());
    rows.into_iter().zip(marks).collect()
}

/// The same for the strips of one relay and of two: they draw the rounds of an outcome as their part of the height of the
/// day, and the title says the outcome.
fn health_twins() -> [(&'static str, Vec<(String, String)>); 4] {
    let relay = |relay| Health {
        relay,
        days: even_week(),
    };
    let drawn = |of: &str, svg: &[Tag], width: f64| -> Vec<String> {
        let days = seen_days(svg, width, 7);
        let days = days.iter().zip(WEEK).zip(ROUNDS);
        days.flat_map(|((marks, day), all)| {
            marks.iter().map(move |mark| {
                let outcome = mark.title.split(" rounds · ").next().unwrap();
                let rounds = (mark.at[1].1 - mark.at[0].1) / 40.0 * all;
                format!("{of}{day} · {outcome} {rounds:.0}")
            })
        })
        .collect()
    };
    let outcomes = |of: &str, row: &[String]| -> Vec<String> {
        // a day with no round has no mark
        let [day, all, answered, limited, refused, failed, unknown, ..] = row else {
            return Vec::new();
        };
        let rounds = [
            ("answered", answered),
            ("limited", limited),
            ("refused", refused),
            ("failed", failed),
            ("unknown", unknown),
        ];
        let sum: f64 = rounds.iter().map(|(_, n)| number(n)).sum();
        assert!(near(number(all), sum, 0.1), "{row:?}");
        let rounds = rounds.iter().filter(|(_, n)| *n != "0");
        rounds
            .map(|(outcome, n)| format!("{of}{day} · {outcome} {n}"))
            .collect()
    };
    let html = health_strip(&frame("h"), 20_785, 7, &[relay("wss://a.example")]);
    let found = tags(&html);
    let panels = svgs(of_form(&found, "chart-w"));
    let one = compared(&html, drawn("", panels[0], 720.0), &|row| outcomes("", row));
    // under a pointer: the outcomes of a day on the strip, and the two medians on the lines
    let rounds = compared(&html, under_a_pointer(panels[0]), &|row| {
        let day = said_day(&row[0]);
        match row {
            [_, why] => vec![format!("{day} · {why}")],
            _ => {
                let said = outcomes("", row);
                let said = said.iter().map(|said| said.split_once(" · ").unwrap().1);
                let said = said.map(|said| said.split_once(' ').unwrap());
                let said: Vec<String> = said.map(|(name, n)| format!("{n} {name}")).collect();
                vec![format!("{day} · {}", said.join(" · "))]
            }
        }
    });
    let medians = compared(&html, under_a_pointer(panels[1]), &|row| {
        let day = said_day(&row[0]);
        match row {
            [_, why] => vec![format!("{day} · {why}")],
            [.., open, read] if open == read => vec![format!("{day} · {open}")],
            [.., open, read] => {
                let [open, read] = [open, read].map(|ms| ms.replace("\u{a0}ms", ""));
                vec![format!("{day} · open · {open} · read · {read}")]
            }
            _ => panic!("{row:?}"),
        }
    });
    let names = ["wss://a.example", ONION];
    let two = health_strip(&frame("h"), 20_785, 7, &names.map(relay));
    let found = tags(two.as_str());
    let strips = svgs(&found);
    let strips = strips.iter().filter(|svg| svg[0].is("ch-rh")).zip(names);
    let marks = strips.flat_map(|(svg, name)| drawn(&format!("{name} "), svg, 600.0));
    let two = compared(&two, marks.collect(), &|row| {
        outcomes(&format!("{} ", row[0]), &row[1..])
    });
    [
        ("health", one),
        ("health of two", two),
        ("rounds under a pointer", rounds),
        ("medians under a pointer", medians),
    ]
}

/// The charts of the reference drawer: for each name its data in the form of this module, and its drawing.
fn reference() -> Json {
    const DRAW: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import chart_data as D, charts as C
ms = lambda t: round(t.timestamp() * 1000)
data = lambda name: D.CHARTS[name]["data"]
rate, days, spark, meter = data("rate-24h"), data("ins-days"), data("spark-relays"), data("meter-coverage")
points = rate["series"][0][1]
json.dump({
    "rate-24h": {"from": ms(points[0][0]), "step": ms(points[1][0]) - ms(points[0][0]), "values": [v for _, v in points]},
    "ins-days": {"first": ms(days["days"][0]) // 86400000, "values": days["values"]},
    "spark-relays": {"rows": [[r[0], r[3]] for r in sorted(spark, key=lambda r: (r[4] is None, -(r[4] or 0)))]},
    "meter-coverage": meter,
    **{n: data(n) for n in ("families-months", "gone-causes", "cover-curve")},
    "html": {n: C.figure(n, "1") for n in ("rate-24h", "ins-days", "spark-relays", "meter-coverage",
                                           "families-months", "gone-causes", "cover-curve")},
}, sys.stdout, default=str)
"#;
    let tools = concat!(env!("CARGO_MANIFEST_DIR"), "/../../design/study/tools");
    let out = Command::new("python3")
        .args(["-B", "-c", DRAW, tools])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The same marks of each class, each point within a pixel.
fn same(name: &str, ours: &[Mark], reference: &[Mark]) {
    let classes = |marks: &[Mark]| {
        marks
            .iter()
            .fold(BTreeMap::<String, Vec<Mark>>::new(), |mut all, m| {
                all.entry(m.class.clone()).or_default().push(m.clone());
                all
            })
    };
    let (ours, reference) = (classes(ours), classes(reference));
    let count = |all: &BTreeMap<String, Vec<Mark>>| -> Vec<(String, usize)> {
        all.iter()
            .map(|(class, marks)| (class.clone(), marks.len()))
            .collect()
    };
    assert!(!reference.is_empty(), "{name}");
    assert_eq!(count(&ours), count(&reference), "{name}");
    for (class, marks) in &ours {
        for (ours, theirs) in marks.iter().zip(&reference[class]) {
            assert_eq!(ours.at.len(), theirs.at.len(), "{name} {class}");
            for (a, b) in ours.at.iter().zip(&theirs.at) {
                assert!(
                    near(a.0, b.0, 1.0) && near(a.1, b.1, 1.0),
                    "{name} {class}: {a:?} for {b:?}"
                );
            }
        }
    }
}

// Property: for one data set, this module draws the marks of the drawer of the design, at the same places; of a
// cumulative curve its three marks. Source of truth: design/study/tools/charts.py with chart_data.py, run here. The
// meter is compared in the smallest box of
// its wide form: in a box of 236 px the design draws the part of 1.3 % 6 px wide, and here it is 10 px
// (`geometry_is_attributes`).
#[test]
fn same_marks_as_reference() {
    let reference = reference();
    let html = |name: &str| tags(reference["html"][name].as_str().unwrap());
    let values = |list: &Json| -> Vec<Value> {
        let list = list.as_array().unwrap().iter();
        list.map(|v| v.as_f64().map_or(Value::None("not recorded"), Value::Whole))
            .collect()
    };
    let boxes = [
        ("chart-w", 720.0),
        ("chart-w", 1100.0),
        ("chart-n", 236.0),
        ("chart-n", 500.0),
    ];

    let rate = &reference["rate-24h"];
    let plot = Plot {
        x: Axis::Time {
            from_ms: rate["from"].as_i64().unwrap(),
            step_ms: rate["step"].as_i64().unwrap(),
        },
        period: "Time",
        unit: "per s",
    };
    let drawn = series(
        &frame("r"),
        &plot,
        &[Series {
            name: "all",
            values: values(&rate["values"]),
        }],
    );
    for (form, width) in boxes {
        let theirs = marks(&html("rate-24h"), form, width);
        same(
            "rate-24h",
            &marks(&tags(drawn.as_str()), form, width),
            &theirs,
        );
    }

    let mut given = values(&reference["ins-days"]["values"]);
    let ended = PartOf::Ended("from 14:20 UTC".to_owned());
    let running = PartOf::Running("until 09:14 UTC".to_owned());
    for (k, of) in [(0, ended), (given.len() - 1, running)] {
        let Value::Whole(v) = given[k] else {
            panic!("no value")
        };
        given[k] = Value::Part(v, of);
    }
    let drawn = columns(
        &frame("i"),
        &days(reference["ins-days"]["first"].as_i64().unwrap()),
        &given,
    );
    for (form, width) in boxes {
        let theirs = marks(&html("ins-days"), form, width);
        same(
            "ins-days",
            &marks(&tags(drawn.as_str()), form, width),
            &theirs,
        );
    }

    let rows: Vec<Series<'_>> = reference["spark-relays"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| one(row[0].as_str().unwrap(), values(&row[1])))
        .collect();
    let drawn = sparklines(&frame("s"), &days(20_785), &rows);
    let theirs = html("spark-relays");
    let starts: Vec<usize> = (0..theirs.len())
        .filter(|i| theirs[*i].is("ch-spark"))
        .collect();
    assert_eq!((drawn.lines.len(), starts.len()), (rows.len(), rows.len()));
    for ((line, from), row) in drawn.lines.iter().zip(starts).zip(&rows) {
        let end = from
            + theirs[from..]
                .iter()
                .position(|t| t.name == "/svg")
                .unwrap();
        same(
            row.name,
            &marks(&tags(line.as_str()), "", 112.0),
            &marks(&theirs[from..=end], "", 112.0),
        );
    }

    let counts = &reference["meter-coverage"];
    let part = |share, name: &'static str| Part {
        share,
        name,
        count: counts[name].as_u64().unwrap_or_default(),
    };
    let given = [
        part(Share::Yes, "served"),
        part(Share::Partly, "announced"),
        part(Share::No, "absent"),
        part(Share::Unknown, "unknown"),
    ];
    let drawn = meter(&frame("m"), &given);
    same(
        "meter-coverage",
        &parts(&tags(drawn.as_str()), "chart-w", 720.0),
        &parts(&html("meter-coverage"), "", 720.0),
    );

    let of_year = |name: &str, month| {
        let given = &reference[name];
        let list = given.get("series").unwrap_or(&given["parts"]);
        let list = list.as_array().unwrap().iter();
        let series = list.map(|s| one(s[0].as_str().unwrap(), values(&s[1])));
        let x = Axis::Months { year: 2026, month };
        (Plot { x, ..months() }, series.collect::<Vec<Series<'_>>>())
    };
    let (plot, mut families) = of_year("families-months", 5);
    for family in &mut families {
        let Value::Whole(v) = family.values[4] else {
            panic!("no value")
        };
        family.values[4] = Value::Low(v);
    }
    let ours = tags(multiples(&frame("f"), &plot, &families).as_str());
    let theirs = html("families-months");
    let (ours, theirs) = (small_charts(&ours), small_charts(&theirs));
    assert_eq!((ours.len(), theirs.len()), (families.len(), families.len()));
    for (((_, ours), (_, theirs)), family) in ours.iter().zip(&theirs).zip(&families) {
        same(
            family.name,
            &marks(ours, "", 240.0),
            &marks(theirs, "", 240.0),
        );
    }

    // the room of the labels at the sides is not the same, so both have a plot of one width; and in a narrow box the
    // design has no last value over its columns, which takes 12 px
    let (plot, causes) = of_year("gone-causes", 6);
    let ours = tags(stacked(&frame("g"), &plot, &causes).as_str());
    let theirs = html("gone-causes");
    let of_plot = |tags: &[Tag], form: &str, width: f64| {
        let from = tags.iter().position(|t| t.is(form)).unwrap();
        let svg = tags[from..].iter().find(|t| t.name == "svg").unwrap();
        let sides = svg.padding("pl-") + svg.padding("pr-");
        marks(tags, form, width + f64::from(sides))
    };
    for (form, width, lower) in [("chart-w", 520.0, 0.0), ("chart-n", 196.0, 12.0)] {
        let mut theirs = of_plot(&theirs, form, width);
        for mark in &mut theirs {
            mark.at.iter_mut().for_each(|(_, y)| *y += lower);
        }
        same("gone-causes", &of_plot(&ours, form, width), &theirs);
    }

    let points: Vec<(u64, f64)> = reference["cover-curve"]["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_u64().unwrap(), p[1].as_f64().unwrap()))
        .collect();
    let ours = tags(curve(&points).as_str());
    let theirs = html("cover-curve");
    let (ours, theirs) = (marked(&ours, "chart-w"), marked(&theirs, "chart-w"));
    assert_eq!((ours.len(), theirs.len()), (3, 3));
    for (ours, theirs) in ours.iter().zip(&theirs) {
        assert!(near(ours.1, theirs.1, 0.001), "{ours:?} for {theirs:?}");
        assert!(near(ours.2, theirs.2, 1.0), "{ours:?} for {theirs:?}");
    }
}

// Property: days without provenance are an empty place with their words in it or over it, and no line goes from the day
// before them to the day after; a month with low coverage, and nothing else, is a hatch as high as its value, with its
// words. Source of truth: the table of the states of a period and "no line crosses a gap" in docs/spec/web.md#charts.
#[test]
fn a_gap_is_an_empty_place() {
    let unrecorded = MissingWord::NotRecorded.label();
    assert_eq!(unrecorded, "not recorded");
    let mut values = whole(&[5.0, 6.0, 0.0, 0.0, 7.0, 8.0, 9.0]);
    values[2] = Value::None(unrecorded);
    values[3] = Value::None(unrecorded);
    let lines = [Series {
        name: "keys",
        values: values.clone(),
    }];
    let found = tags(series(&frame("d"), &days(20_785), &lines).as_str());
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        assert!(marks.iter().all(|m| !m.class.contains("hatchbox")));
        let left = f64::from(svgs(of_form(&found, form))[0][0].padding("pl-"));
        let right = f64::from(svgs(of_form(&found, form))[0][0].padding("pr-"));
        let [from, to] = [2.0, 4.0].map(|day| day / 7.0 * (width - left - right));
        let line: Vec<&Mark> = marks
            .iter()
            .filter(|m| m.class.starts_with("line"))
            .collect();
        assert_eq!(line.iter().map(|m| m.at.len()).collect::<Vec<_>>(), [2, 3]);
        for piece in &marks {
            let all_before = piece.at.iter().all(|(x, _)| *x <= from);
            let all_after = piece.at.iter().all(|(x, _)| *x >= to);
            assert!(
                all_before || all_after,
                "{form}: {piece:?} crosses {from} to {to}"
            );
        }
        // in the empty place where that is as wide as the words, else over it with a line down to it
        let labels = texts(&at_rest(found.clone()), form, width);
        let words: Vec<_> = (labels.iter())
            .filter(|(.., text)| text == unrecorded)
            .collect();
        let [(start, end, _)] = words[..] else {
            panic!("{form}: {labels:?}")
        };
        let middle = f64::midpoint(*start, *end) - left;
        assert!(near(middle, f64::midpoint(from, to), 4.0), "{middle}");
        let is_inside = start - left >= from && end - left <= to;
        let leads = of_form(&found, form).iter().filter(|t| t.is("lead"));
        assert_eq!(
            (is_inside, leads.count()),
            (form == "chart-w", usize::from(form != "chart-w"))
        );
    }

    // the label of the last value ends before the empty place of the period after it
    let mut late = whole(&[70.0, 80.0, 90.0, 10_100.0]);
    late.push(Value::None("not yet"));
    let found = tags(columns(&frame("n"), &days(20_785), &late).as_str());
    let labels = texts(&found, "chart-w", 720.0);
    let label = labels.iter().find(|(.., text)| text.starts_with("10,100"));
    let (_, end, text) = label.unwrap();
    let svg = &svgs(of_form(&found, "chart-w"))[0][0];
    let [left, right] = ["pl-", "pr-"].map(|side| f64::from(svg.padding(side)));
    let from = left + 0.8 * (svg.wide(720.0) - left - right);
    assert!(*end <= from + 0.5, "{text}: {end} over {from}");

    let months = Plot {
        x: Axis::Months {
            year: 2026,
            month: 9,
        },
        period: "Month",
        unit: "events",
    };
    let values = [
        Value::Whole(50e6),
        Value::Low(20e6),
        Value::Whole(56e6),
        Value::Whole(58e6),
    ];
    let found = tags(columns(&frame("l"), &months, &values).as_str());
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let low: Vec<&Mark> = marks
            .iter()
            .filter(|m| m.class == "hatchbox lowbar")
            .collect();
        assert_eq!(low.len(), 1);
        assert_eq!(low[0].title, "October 2026 · 20,000,000 · low coverage");
        let highest = marks
            .iter()
            .find(|m| m.title.starts_with("December 2026"))
            .unwrap();
        let height = |m: &Mark| m.at[1].1 - m.at[0].1;
        assert!(near(height(low[0]) / height(highest), 20.0 / 58.0, 0.01));
    }
    // the key of the hatch, the note of the table, and under a pointer in each of the two drawings
    let said = found.iter().filter(|t| t.text == "low coverage");
    assert_eq!(said.count(), 4);
}

// Property: a day with no census near the end of a chart hides no other day, in a box of any width: over the last day stands
// its own column alone, and each drawing says of which day it has no number. Source of truth: the days written here.
#[test]
fn a_missing_day_hides_no_other() {
    let why = "not measured by this installation";
    let mut values = whole(&[2_000.0; 70]);
    values[68] = Value::None(why);
    let found = tags(columns(&frame("c"), &days(20_727), &values).as_str());
    for (form, width) in [
        ("chart-w", 720.0),
        ("chart-w", 1_200.0),
        ("chart-n", 236.0),
        ("chart-n", 719.0),
    ] {
        let svg = &svgs(of_form(&found, form))[0][0];
        let plot = svg.wide(width) - f64::from(svg.padding("pl-") + svg.padding("pr-"));
        let marks = marks(&found, form, width);
        let over = |day: f64| {
            let (from, to) = (day / 70.0 * plot, (day + 1.0) / 70.0 * plot);
            let there = marks
                .iter()
                .filter(move |m| m.at[1].0 > from && m.at[0].0 < to);
            there.map(|m| m.class.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(over(69.0), ["bar"], "{form} {width}");
        assert_eq!(over(68.0), [""; 0], "{form} {width}");
        let drawn = at_rest(of_form(&found, form).to_vec());
        let is_named = drawn.iter().any(|t| t.text == why) && drawn.iter().any(|t| t.is("lead"));
        let under = format!("No number: 8 December 2026 ({why})");
        assert_ne!(is_named, drawn.iter().any(|t| t.text == under), "{form}");
    }
}

// Property: a chart with many empty places says each reason a few times and not at each place, and the words under it name the
// first ones that have none and how many more there are. Source of truth: the values here.
#[test]
fn many_gaps_have_few_words() {
    let of = |k: u32| match k % 6 {
        3 => Value::None("no event seen"),
        _ => Value::Whole(f64::from(k + 1)),
    };
    let values: Vec<Value> = (0..60).map(of).collect();
    let found = tags(columns(&frame("c"), &days(20_727), &values).as_str());
    let wide = at_rest(of_form(&found, "chart-w").to_vec());
    let said = wide.iter().filter(|t| t.text == "no event seen").count();
    assert!((1..=3).contains(&said), "{said}");
    let under = wide.iter().find(|t| t.text.starts_with("No number: "));
    let under = &under.unwrap().text;
    let more = 10 - said - 3;
    assert!(
        under.ends_with(&format!(" and {more} more (no event seen)")),
        "{under}"
    );
}

/// The labels of the y axis of a form, each with its height, from the lowest.
fn labels(tags: &[Tag], form: &str) -> Vec<(f64, f64)> {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    tags[from..]
        .iter()
        .take_while(|t| t.name != "/div")
        .filter(|t| {
            t.name == "text"
                && t.is("tick")
                && t.get("x") == Some("0%")
                && t.get("dx") == Some("-8")
        })
        .map(|t| (number(&t.text), t.px("y")))
        .collect()
}

// Property: the axis of a count starts at 0 on the floor of the plot and is linear, for a small, a large, an equal and
// a zero value; a scale whose buckets double says "log scale". Source of truth: the rules of docs/spec/web.md#charts,
// read back from the labels of the axis.
#[test]
fn counts_start_at_zero() {
    let cases: [&[f64]; 8] = [
        &[1.0, 0.0],
        &[0.0, 0.0],
        &[7.0, 7.0, 7.0],
        &[999.0, 1000.0],
        &[0.000_4, 0.0002],
        &[1e6 - 1.0, 1e6],
        &[58_212_004.0, 55_973_081.0],
        &[9e15, 1.0],
    ];
    for values in cases {
        let line = [Series {
            name: "all",
            values: whole(values),
        }];
        for html in [
            columns(&frame("c"), &days(20_785), &whole(values)),
            series(&frame("s"), &days(20_785), &line),
        ] {
            let found = tags(html.as_str());
            for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
                let labels = labels(&found, form);
                assert!(
                    labels.len() >= 2 && labels[0].0 == 0.0,
                    "{values:?} {form}: {labels:?}"
                );
                let unit = labels[1].0;
                let steps = f64::from(u32::try_from(labels.len() - 1).unwrap());
                let step = (labels[labels.len() - 1].1 - labels[0].1) / steps;
                assert!(step < 0.0 && unit > 0.0);
                for (i, (value, y)) in labels.iter().enumerate() {
                    let i = f64::from(u32::try_from(i).unwrap());
                    // a line of the grid stands on a whole pixel
                    assert!(
                        near(*value, unit * i, unit * 0.01)
                            && near(*y, labels[0].1 + step * i, 1.0),
                        "{labels:?}"
                    );
                }
                // no mark is under the floor or over the plot
                for mark in marks(&found, form, width) {
                    assert!(
                        mark.at.iter().all(|(_, y)| *y <= labels[0].1 && *y >= 12.0),
                        "{values:?} {form} {mark:?}"
                    );
                }
            }
            assert!(!html.as_str().contains("log scale"));
        }
    }
    let buckets = |log| Plot {
        x: Axis::Buckets {
            names: ["1 s", "2 s", "4 s", "8 s"].map(ToOwned::to_owned).into(),
            log,
            marks: vec![(1, "half by here")],
        },
        period: "Delay",
        unit: "events",
    };
    let values = whole(&[4.0, 3.0, 2.0, 1.0]);
    let drawn = columns(&frame("b"), &buckets(true), &values);
    assert!(drawn.as_str().contains("log scale"));
    // a bucket has its words in both forms, and the last one is no newest value
    assert_eq!(drawn.as_str().matches("half by here").count(), 2);
    assert!(
        !columns(&frame("b"), &buckets(false), &values)
            .as_str()
            .contains("log scale")
    );
}

/// The texts of the drawings of a form in its smallest box, `width` pixels wide: the first and the last pixel of each,
/// from the start of the figure, by the advance of the two faces at 12 px (mono 6 px, words at most 6.5 px) and of the
/// mono face at 13 px (7 px), and its words.
fn texts(tags: &[Tag], form: &str, width: f64) -> Vec<(f64, f64, String)> {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    let form = tags[from..].split(|t| t.name == "/div").next().unwrap();
    let mut out = Vec::new();
    for svg in svgs(form) {
        let [left, right] = ["pl-", "pr-"].map(|side| f64::from(svg[0].padding(side)));
        let plot = svg[0].wide(width) - left - right;
        assert!(plot > 0.0);
        for (i, text) in svg.iter().enumerate().filter(|(_, t)| t.name == "text") {
            let (mut words, mut wide) = (String::new(), 0.0);
            for part in svg[i..].iter().take_while(|t| t.name != "/text") {
                let prose = ["u", "word", "note"].iter().any(|class| part.is(class));
                let count = f64::from(u32::try_from(part.text.chars().count()).unwrap());
                wide += count
                    * match part {
                        _ if part.is("lab") => 7.0,
                        _ if prose => 6.5,
                        _ => 6.0,
                    };
                if part.name == "tspan" {
                    wide += part.px("dx");
                }
                words.push_str(&part.text);
            }
            let at = left + along(text, "x", plot) + text.px("dx");
            let start = match text.get("text-anchor") {
                None => at,
                Some("middle") => at - wide / 2.0,
                Some("end") => at - wide,
                other => panic!("{other:?}"),
            };
            out.push((start, start + wide, words));
        }
    }
    out
}

/// The box of the words under a pointer stays in the figure too, in its smallest box.
fn tips_stay_inside(form: &[Tag], width: f64) {
    let mut tips = 0;
    for svg in svgs(form) {
        let [left, right] = ["pl-", "pr-"].map(|side| f64::from(svg[0].padding(side)));
        let width = svg[0].wide(width);
        for hit in hits(svg) {
            let from = left + along(hit.tip, "x", width - left - right) + hit.plate.px("x");
            let to = from + hit.plate.px("width");
            assert!(
                from >= -0.01 && to <= width + 0.01,
                "{}: {from} to {to}",
                hit.words
            );
            tips += 1;
        }
    }
    assert!(tips > 0);
}

// Property: no text of a chart leaves its figure in the smallest box of its form, so no digit is cut, and the label at
// the end of a line has its number whole and three characters of its name at least. Source of truth: "a text leaves its
// figure" fails the build of the design (design/study/SPEC.md, section 11), and every count is below 2^53
// (docs/spec/api.md#conventions).
#[test]
fn labels_stay_whole() {
    let gap = Value::None("not recorded");
    for (most, less) in [
        (10_000.0, 7.0),
        (4_000_000.0, 2_400_000.0),
        (999_999_999_999.0, 123_456_789.0),
        (9_007_199_254_740_991.0, 9_007_199_254_740_990.0),
    ] {
        let last = |v: f64| vec![Value::Whole(v / 2.0), Value::Whole(v)];
        let before_a_gap = |v: f64| [last(v), vec![gap.clone()]].concat();
        let shapes: [&dyn Fn(f64) -> Vec<Value>; 2] = [&last, &before_a_gap];
        for of in shapes {
            let line = |name, v| Series {
                name,
                values: of(v),
            };
            let two = [line("signed an event", most), line("wrote a note", less)];
            let low = [of(most), vec![Value::Low(most), gap.clone()]].concat();
            for (what, html, ends) in [
                (
                    "two lines",
                    series(&frame("t"), &days(20_785), &two),
                    vec![("si", most), ("wr", less)],
                ),
                (
                    "one line",
                    series(&frame("s"), &days(20_785), &two[..1]),
                    vec![("", most)],
                ),
                (
                    "columns",
                    columns(&frame("c"), &days(20_785), &of(most)),
                    vec![("", most)],
                ),
                (
                    "low",
                    columns(&frame("l"), &days(20_785), &low),
                    vec![("", most)],
                ),
            ] {
                let found = tags(html.as_str());
                if what == "two lines" {
                    let key = words(&found);
                    assert!(
                        key.contains("signed an event") && key.contains("wrote a note"),
                        "{key}"
                    );
                }
                for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
                    tips_stay_inside(of_form(&found, form), width);
                    let texts = texts(&at_rest(found.clone()), form, width);
                    for (from, to, words) in &texts {
                        assert!(
                            *from >= 0.0 && *to <= width,
                            "{what} {form}: {words:?} from {from} to {to}"
                        );
                    }
                    for (name, v) in &ends {
                        let whole = fmt::count(format!("{v}").parse().unwrap());
                        // the narrow one has no room for a name: the key has them whole
                        let name = if form == "chart-n" { "" } else { *name };
                        assert!(
                            texts
                                .iter()
                                .any(|(_, _, t)| t.starts_with(name) && t.contains(&whole)),
                            "{what} {form}: {name} {whole} in {texts:?}"
                        );
                    }
                }
            }
            // a stack in a wide box: each part after its name, or before a gap the whole
            let found = tags(stacked(&frame("k"), &days(20_785), &two).as_str());
            let texts = texts(&at_rest(found), "chart-w", 720.0);
            let values = if of(most).len() == 2 {
                vec![("signed", most), ("wrote", less), ("all", most + less)]
            } else {
                vec![("", most + less)]
            };
            for (name, v) in values {
                let whole = fmt::count(format!("{v}").parse().unwrap());
                let mut said = texts.iter().map(|(_, _, words)| words);
                assert!(
                    said.any(|t| t.starts_with(name) && t.contains(&whole)),
                    "stack: {name} {whole} in {texts:?}"
                );
            }
        }
    }
    for (what, html) in every_form() {
        let found = at_rest(tags(html.as_str()));
        // the names of the days under strips have the one drawing for every box
        for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0), ("strips", 236.0)] {
            if !found.iter().any(|t| t.is(form)) || found.iter().any(|t| t.is("meter")) {
                continue;
            }
            for (from, to, words) in texts(&found, form, width) {
                assert!(
                    from >= -0.01 && to <= width + 0.01,
                    "{what} {form}: {words:?} from {from} to {to}"
                );
            }
        }
    }
}

// Property: where a chart has more periods than a pointer can choose, its whole columns are one path, with a piece as high as
// each value, and those of low coverage one group of hatches; none is left out. Source of truth: the values.
#[test]
fn columns_of_many_periods() {
    let value = |k: u32| match k % 10 {
        3 => Value::Low(60.0),
        of => Value::Whole(f64::from(of + 1) * 10.0),
    };
    let values: Vec<Value> = (0..100).map(value).collect();
    let narrow = Frame {
        is_narrow: true,
        ..frame("m")
    };
    let found = tags(columns(&narrow, &days(20_000), &values).as_str());
    let bars: Vec<&Tag> = found.iter().filter(|t| t.is("bar")).collect();
    let [path] = bars[..] else {
        panic!("one path: {}", bars.len());
    };
    // `M12.5 1000V400H13.5V1000Z`: from the floor to the height of its value
    let top = |piece: &str| -> f64 {
        let (_, up) = piece.split_once('V').unwrap();
        up.split('H').next().unwrap().parse().unwrap()
    };
    let d = path.get("d").unwrap();
    let heights: Vec<f64> = d.split('M').skip(1).map(|p| 1000.0 - top(p)).collect();
    let whole: Vec<f64> = values
        .iter()
        .filter_map(|value| match value {
            Value::Whole(v) => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(heights.len(), whole.len());
    for (height, value) in heights.iter().zip(&whole) {
        assert!(near(height / heights[8], value / 100.0, 0.002), "{value}");
    }
    let is_group = |t: &Tag| t.name == "g" && t.is("hatchbox");
    let from = found.iter().position(is_group).unwrap();
    let hatches = found[from + 1..].iter().take_while(|t| t.name == "rect");
    assert_eq!(hatches.count(), 10);
    assert!(words(&found).contains("low coverage"));
}

// Property: a stacked column of a period that still runs is an outline as high as its whole with its parts inside, and says
// "so far". Source of truth: "the running month as an outline" of docs/spec/web.md#stats-page, and the values.
#[test]
fn a_running_stack_is_an_outline() {
    let part = |name, last| Series {
        name,
        values: vec![Value::Whole(30.0), Value::so_far(last)],
    };
    let parts = [part("covered", 10.0), part("refused", 5.0)];
    let found = tags(stacked(&frame("s"), &days(20_795), &parts).as_str());
    for (form, box_width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, box_width);
        let of =
            |class: &str| -> Vec<&Mark> { marks.iter().filter(|m| m.class == class).collect() };
        let (outline, covered, refused) = (of("bar-part"), of("band cp-1"), of("band cp-2"));
        assert_eq!((outline.len(), covered.len(), refused.len()), (1, 2, 2));
        let high = |m: &Mark| m.at[1].1 - m.at[0].1;
        let wide = |m: &Mark| m.at[1].0 - m.at[0].0;
        let parts = high(covered[1]) + high(refused[1]);
        assert!(near(high(outline[0]), parts, 0.05), "{form}: {parts}");
        assert!(wide(covered[1]) < wide(outline[0]), "{form}: inside");
        assert!(near(wide(covered[0]), wide(outline[0]), 0.1), "{form}");
    }
    assert!(words(&found).contains("so far"));
}

// Property: a line says its last, its largest and its smallest value beside it, columns say the last and the largest, and
// no label of a value covers a point of a line. Source of truth: "direct label" in the rules of docs/spec/web.md#charts.
#[test]
fn values_have_labels() {
    let values = whole(&[50.0, 91.0, 40.0, 23.0, 40.0, 62.0]);
    let line = |name| Series {
        name,
        values: values.clone(),
    };
    let said = |html: String, form: &str| -> Vec<String> {
        let found = at_rest(tags(html.as_str()));
        let from = found.iter().position(|t| t.is(form)).unwrap();
        let mut said: Vec<String> = found[from..]
            .iter()
            .take_while(|t| t.name != "/div")
            .filter(|t| t.name == "tspan" && t.is("val"))
            .map(|t| t.text.clone())
            .collect();
        said.sort();
        said
    };
    for form in ["chart-w", "chart-n"] {
        let one = series(&frame("s"), &days(20_785), &[line("all")]);
        assert_eq!(said(one, form), ["23", "62", "91"], "{form}");
        let bars = columns(&frame("c"), &days(20_785), &values);
        assert_eq!(said(bars, form), ["62", "91"], "{form}");
    }

    let near_it = whole(&[45.0, 82.0, 36.0, 18.0, 36.0, 55.0]);
    let two = [
        line("a"),
        Series {
            name: "b",
            values: near_it,
        },
    ];
    let found = tags(series(&frame("t"), &days(20_785), &two).as_str());
    let points: Vec<(f64, f64)> = marks(&found, "chart-w", 1000.0)
        .iter()
        .filter(|m| m.class.starts_with("line"))
        .flat_map(|m| m.at.clone())
        .collect();
    let plot = points[5].0 / 5.5 * 6.0;
    let from = found.iter().position(|t| t.is("chart-w")).unwrap();
    let mut over = 0;
    for label in found[from..]
        .iter()
        .take_while(|t| t.name != "/div")
        .filter(|t| t.name == "text" && t.is("halo"))
    {
        let x = along(label, "x", plot);
        for (_, y) in points.iter().filter(|(at, _)| near(*at, x, 0.1)) {
            over += 1;
            assert!(!near(label.px("y") - 4.0, *y, 8.0), "{label:?} on {y}");
        }
    }
    assert!(over >= 4, "{over}");
}

/// What the rows of `chart::spread` are, and what its axis is.
const AXIS: [&str; 2] = ["the notes of November", "from the first arrival"];

/// Every form with every kind of value, and the charts that have nothing or next to nothing to draw.
fn every_form() -> Vec<(&'static str, String)> {
    let spread = Spread {
        name: "10 to 19 relays".to_owned(),
        events: 7,
        within: [1, 604_800_000, 604_800_000].map(|ms| (ms, Html::text("under 7 d"))),
    };
    let mixed = vec![
        Value::Whole(5.0),
        Value::None("not recorded"),
        Value::Low(3.0),
        Value::so_far(2.0),
    ];
    let nan = whole(&[1.0, f64::NAN, f64::INFINITY, -4.0, 2.0]);
    let all_gaps = vec![Value::None("not measured here"); 3];
    let inputs: [(&str, Vec<Value>); 7] = [
        ("mixed", mixed),
        ("no point", Vec::new()),
        ("one point", whole(&[7.0])),
        ("equal points", whole(&[7.0; 5])),
        ("a NaN", nan),
        ("no value", all_gaps),
        ("two years", whole(&[1e9; 731])),
    ];
    let spread = chart::spread(&frame("p"), AXIS, &[spread.clone(), spread]);
    let mut out = vec![("spread", format!("{}{}", spread.figure, spread.numbers))];
    for (name, values) in inputs {
        let two = [
            Series {
                name: "signed an event",
                values: values.clone(),
            },
            Series {
                name: "wrote a note",
                values: values.clone(),
            },
        ];
        out.push((name, columns(&frame("c"), &days(20_785), &values)));
        let then = Then {
            name: "a year before",
            values: vec![vec![Some(9.0); values.len()]; 2],
        };
        let against = |chart: Chart| format!("{}{}", chart.figure, chart.numbers);
        let lone = chart::columns_against(&frame("d"), &days(20_785), &values, Some(&then));
        out.push((name, against(lone)));
        let both = chart::multiples_against(&frame("e"), &days(20_785), &two, Some(&then));
        out.push((name, against(both)));
        out.push((name, series(&frame("s"), &days(20_785), &two[..1])));
        out.push((name, series(&frame("t"), &days(20_785), &two)));
        out.push((name, small(&frame("t"), &days(20_785), &two[0].values)));
        out.push((name, multiples(&frame("m"), &days(20_785), &two)));
        out.push((name, stacked(&frame("k"), &days(20_785), &two)));
        let spark = sparklines(&frame("p"), &days(20_785), &[one("relay", values)]);
        let lines = spark.lines.iter().chain([&spark.numbers]);
        out.extend(lines.map(|html| (name, html.as_str().to_owned())));
    }
    let part = |name, share, count| Part { share, name, count };
    for counts in [
        [1_000_000, 1, 1, 1, 1],
        [1, 0, 0, 0, 0],
        [0; 5],
        [u64::MAX, u64::MAX, 1, 0, 3],
        [3, 3, 3, 3, 3],
    ] {
        let parts = [
            part("covered", Share::Yes, counts[0]),
            part("partly", Share::Partly, counts[1]),
            part("refused", Share::Unknown, counts[2]),
            part("absent", Share::No, counts[3]),
            part("not asked", Share::Unknown, counts[4]),
        ];
        out.push(("meter", meter(&frame("m"), &parts)));
        out.push(("meter bar", meter_bar("Coverage", &parts).to_string()));
    }
    out.extend(own_forms());
    out
}

/// The forms that have rows of their own, each with an ordinary input and with the smallest, the largest and a wrong one.
fn own_forms() -> Vec<(&'static str, String)> {
    let band = |windows| Band::of_method(Some(ONION), Method::Req, windows, f64::NAN);
    let odd = [
        window(0, 1, Status::Open),
        window(5, u64::MAX, Status::Inconsistent),
    ];
    // a round each second of the day, for each outcome
    let largest = [86_400; 5];
    let relay = |relay, days| Health { relay, days };
    let extremes: Vec<Arrival<'_>> = [i64::MIN, -2_000, 0, 1, 2_000, i64::MAX]
        .map(|delay| Arrival {
            delay_ms: Some(delay),
            first_seen_ms: delay,
            ..arrival(ONION, Method::Live, 0)
        })
        .into();
    let ranking = |whole| Ranking {
        things: "Relay",
        unit: "Events",
        whole,
        rows: 20,
        compared: Compared::Position("2026-10"),
    };
    let rank = |value| Rank {
        name: ONION,
        link: None,
        counted: None,
        value,
        before: Some(u64::MAX),
    };
    let year = 31_536_000;
    vec![
        ("bands", year_of_bands()),
        (
            "bands",
            bands(&frame("b"), dates(0, u64::MAX), &[band(&odd), band(&[])]),
        ),
        ("bands", bands(&frame("b"), dates(0, 1), &[band(&odd)])),
        (
            "bands",
            bands(&frame("b"), dates(50 * year, 57 * year), &[]),
        ),
        (
            "health",
            health_strip(&frame("h"), 20_785, 7, &[relay("wss://a.example", week())]),
        ),
        (
            "health",
            health_strip(
                &frame("h"),
                20_785,
                1,
                &[relay(
                    ONION,
                    vec![day(WEEK[0], largest, Some((0, (1 << 53) - 1)))],
                )],
            ),
        ),
        (
            "health",
            health_strip(&frame("h"), 20_785, 730, &[relay(ONION, week())]),
        ),
        (
            "health",
            health_strip(
                &frame("h"),
                20_785,
                30,
                &[
                    relay("wss://a.example", week()),
                    relay(ONION, vec![day(WEEK[3], largest, None)]),
                    relay("wss://none.example", Vec::new()),
                ],
            ),
        ),
        ("timeline", timeline(&frame("t"), u64::MAX, &extremes)),
        ("timeline", timeline(&frame("t"), 0, &extremes[..1])),
        (
            "ranked",
            ranked(
                &frame("r"),
                &ranking(Whole::Parts(["relay", "relays"])),
                &[rank(u64::MAX), rank(u64::MAX)],
            ),
        ),
        (
            "ranked",
            ranked(&frame("r"), &ranking(Whole::Overlap(0)), &[rank(0)]),
        ),
        (
            "cumulative",
            curve(&cover(1_482, &[(1.0, 0.19), (1_482.0, 1.0)])),
        ),
        ("cumulative", curve(&[(1, 0.0), (u64::MAX, 7.0)])),
        (
            "cumulative",
            curve(&[(1, f64::INFINITY), (2, 0.5), (2, 0.4), (3, 0.1)]),
        ),
    ]
}

// Property: no form writes a style, a colour or a font, or a number that is none; and a part that is not zero is at
// least 10 px wide in a box of 236 px, as is a hatch. Source of truth: the row "Charts" of docs/spec/web.md#technology
// and the layout rule of the stylesheet.
#[test]
fn geometry_is_attributes() {
    let (mut narrow, mut hatched) = (0, 0);
    for (name, html) in every_form() {
        let found = tags(html.as_str());
        for tag in &found {
            for (attribute, value) in &tag.attributes {
                assert!(
                    !["style", "stroke", "font-family", "font-size", "color"]
                        .contains(&attribute.as_str()),
                    "{name}: {tag:?}"
                );
                assert!(
                    attribute != "fill" || value.starts_with("url(#pat-"),
                    "{name}: {tag:?}"
                );
                assert!(
                    !["NaN", "inf"].iter().any(|bad| value.contains(bad)),
                    "{name}: {tag:?}"
                );
            }
            assert!(
                !tag.text.contains("NaN") && !tag.text.contains("inf"),
                "{name}: {}",
                tag.text
            );
        }
        if name.starts_with("meter") && found.iter().any(|t| t.is("meter")) {
            let figure = found.iter().any(|t| t.is("chart-n"));
            for part in parts(&found, if figure { "chart-n" } else { "" }, 236.0) {
                narrow += 1;
                assert!(part.at[1].0 - part.at[0].0 >= 10.0, "{name}: {part:?}");
                assert!(part.at[1].0 <= 236.01, "{name}: {part:?}");
            }
        }
        for (width, svg) in in_smallest_boxes(&found) {
            let mut marks = marks(svg, "", width);
            marks.retain(|m| m.class == "hatchbox");
            for mark in &marks {
                // a narrow hatch has one of the least width under it
                let middle = f64::midpoint(mark.at[0].0, mark.at[1].0);
                let there = marks
                    .iter()
                    .filter(|m| m.at[0].0 <= middle && middle <= m.at[1].0);
                let wide = there.map(|m| m.at[1].0 - m.at[0].0).fold(0.0, f64::max);
                hatched += 1;
                assert!(wide >= 9.99, "{name}: {mark:?} is {wide} px wide");
            }
        }
    }
    assert!(hatched > 10, "{hatched}");
    assert!(narrow > 20);
}

// Property: a chart with nothing to draw says so and draws no line at zero; one value is seen; equal values are one
// flat line; and a number that is none is a gap with words. Source of truth: "unknown is not zero"
// (docs/spec/web.md#states).
#[test]
fn odd_values_are_named() {
    let line = |values: Vec<Value>| {
        tags(
            series(
                &frame("s"),
                &days(20_785),
                &[Series {
                    name: "all",
                    values,
                }],
            )
            .as_str(),
        )
    };
    let empty = line(Vec::new());
    assert!(empty.iter().any(|t| t.text == "No period to draw."));
    assert!(empty.iter().all(|t| t.name != "path" && t.name != "table"));

    // a value alone between two gaps is seen
    let two = ["all", "new"].map(|name| Series {
        name,
        values: vec![Value::Whole(7.0), Value::None("not yet"), Value::Whole(7.0)],
    });
    let one = tags(series(&frame("s"), &days(20_785), &two).as_str());
    let one = marks(&one, "chart-w", 720.0);
    let dot = one
        .iter()
        .find(|m| m.class.starts_with("mk") || m.class == "mk")
        .unwrap();
    let mut lines = one.iter().filter(|m| m.class.starts_with("line"));
    let piece = lines.next_back().unwrap();
    assert!(near(dot.at[0].0, piece.at[0].0, 0.02) && near(dot.at[0].1, piece.at[0].1, 0.02));
    assert!(dot.at[0].1 > TOP && dot.at[0].1 < TOP + 150.0);

    let equal = marks(&line(whole(&[7.0; 5])), "chart-w", 720.0);
    let piece = equal.iter().find(|m| m.class.starts_with("line")).unwrap();
    assert_eq!(piece.at.len(), 5);
    assert!(piece.at.iter().all(|(_, y)| near(*y, piece.at[0].1, 0.001)));

    let found = line(whole(&[1.0, f64::NAN, f64::NEG_INFINITY, -4.0, 2.0]));
    let drawn = marks(&found, "chart-w", 720.0);
    assert!(drawn.iter().all(|m| m.class != "hatchbox"));
    assert!(words(of_form(&found, "chart-w")).contains("no value"));
    // the three days with no number have one reason, so they are one row
    let rows = table(&found);
    assert_eq!(rows.len(), 3);
    assert!(rows[1][0].contains(" to ") && rows[1][1] == "no value");
}

// Property: the numbers of all charts of a page stand in one fold; with `tables=open` it is open, and with no such
// parameter or another value it is closed. Source of truth: docs/spec/web.md#technology.
#[tokio::test]
async fn tables_open() {
    async fn page(tables: Tables) -> Html {
        #[derive(askama::Template)]
        #[template(
            source = r#"{% extends "base.html" %}{% block main %}{% for chart in charts %}{{ chart.figure }}{% endfor %}{% endblock %}"#,
            ext = "html"
        )]
        struct Charts {
            page: bigbrotr_serve::web::Page,
            charts: Vec<Chart>,
        }
        let values = whole(&[1.0, 2.0]);
        let lines = [Series {
            name: "all",
            values: values.clone(),
        }];
        let parts = [
            Part {
                share: Share::Yes,
                name: "covered",
                count: 3,
            },
            Part {
                share: Share::Unknown,
                name: "not asked",
                count: 1,
            },
        ];
        let spark = sparklines(&frame("c"), &days(20_785), &[one("relay", values.clone())]);
        let charts = vec![
            chart::columns(&frame("a"), &days(20_785), &values),
            chart::series(&frame("b"), &days(20_785), &lines),
            chart::meter(&frame("d"), &parts),
            chart::multiples(&frame("e"), &days(20_785), &lines),
            chart::stacked(&frame("f"), &days(20_785), &lines, Looks::Data),
            chart::health_strip(
                &frame("g"),
                20_785,
                7,
                &[Health {
                    relay: "wss://a.example",
                    days: week(),
                }],
            ),
            chart::timeline(
                &frame("h"),
                1_795_874_591,
                &[arrival("wss://a.example", Method::Live, 3_100)],
                Rest::default(),
            ),
            chart::bands(
                &frame("i"),
                dates(0, DAY),
                &[Band::of_method(
                    None,
                    Method::Req,
                    &[window(0, 9, Status::Ok)],
                    0.0,
                )],
            ),
            chart::cumulative(
                &frame("j"),
                &Cover {
                    things: "relays",
                    whole: "events",
                    curves: &[Curve {
                        name: "all",
                        points: &[(1, 1.0)],
                    }],
                },
            ),
        ];
        let mut numbers: Vec<Html> = charts.iter().map(|c: &Chart| c.numbers.clone()).collect();
        numbers.push(spark.numbers);
        Html::of(&Charts {
            page: bigbrotr_serve::web::Page {
                numbers,
                tables,
                ..bigbrotr_serve::web::Page::default()
            },
            charts,
        })
    }
    let db = TempDb::unmigrated().await;
    let web = Pages::default().public("/probe/charts", on_get(page));
    let addr = start(bare(&db).await, Routes::default(), web).await;
    for (query, open) in [
        ("", false),
        ("?tables=open", true),
        ("?since=1&tables=open", true),
        ("?tables=closed", false),
        ("?tables", false),
    ] {
        let answer = get(addr, &format!("/probe/charts{query}")).await;
        assert_eq!(answer.status, 200);
        let found = tags(answer.text());
        let numbers: Vec<&Tag> = found.iter().filter(|t| t.is("chart-nums")).collect();
        assert_eq!(numbers.len(), 10);
        let folds: Vec<&Tag> = found.iter().filter(|t| t.name == "details").collect();
        assert_eq!(folds.len(), 1, "{query}");
        assert_eq!(folds[0].get("open").is_some(), open, "{query}");
        // each drawing names its numbers
        for tag in found
            .iter()
            .filter(|t| t.get("role") == Some("img") && t.name != "/svg")
        {
            let id = tag.get("aria-describedby").unwrap();
            assert!(numbers.iter().any(|t| t.get("id") == Some(id)), "{id}");
            assert!(!tag.get("aria-label").unwrap().is_empty());
        }
        // each hatch finds its own pattern, and no two elements have one name
        let mut ids: Vec<&str> = found.iter().filter_map(|t| t.get("id")).collect();
        let fills = found.iter().filter_map(|t| t.get("fill"));
        for pattern in fills.filter_map(|fill| fill.strip_prefix("url(#")) {
            assert!(ids.contains(&pattern.trim_end_matches(')')), "{pattern}");
        }
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all);
    }
}

const DAY: u64 = 86_400;
const ONION: &str = "ws://b4voatfeqlwlyipnmfwwqk2fh6dryjpsvoxbl2hcsdjztoct52c63qyd.onion";
const NEVER: &str = "not asked";

/// Each SVG of `tags` that is in no other one.
fn svgs(tags: &[Tag]) -> Vec<&[Tag]> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0, 0);
    for (i, tag) in tags.iter().enumerate() {
        match tag.name.as_str() {
            "svg" => {
                from = if depth == 0 { i } else { from };
                depth += 1;
            }
            "/svg" => {
                depth -= 1;
                if depth == 0 {
                    out.push(&tags[from..=i]);
                }
            }
            _ => {}
        }
    }
    out
}

/// Each drawing of a figure with the width of the smallest box that the stylesheet gives it: the two forms, the band
/// of a table cell (`td.bandc`), the column of a small chart (`.ch-mults`), and the strips of relays under each other.
fn in_smallest_boxes(tags: &[Tag]) -> Vec<(f64, &[Tag])> {
    let forms = |form: &str| {
        let from = tags.iter().position(|t| t.is(form));
        let form = from.map(|from| tags[from..].split(|t| t.name == "/div").next().unwrap());
        form.map(svgs).unwrap_or_default()
    };
    let of = |class: &str| {
        svgs(tags)
            .into_iter()
            .filter(|svg| svg[0].is(class))
            .collect()
    };
    [
        (720.0, forms("chart-w")),
        (236.0, forms("chart-n")),
        (160.0, of("ch-band")),
        (200.0, of("ch-mult")),
        (
            236.0,
            match tags.iter().any(|t| t.is("chart-w")) {
                true => Vec::new(),
                false => of("ch-rh"),
            },
        ),
    ]
    .into_iter()
    .flat_map(|(width, svgs): (f64, Vec<&[Tag]>)| svgs.into_iter().map(move |svg| (width, svg)))
    .collect()
}

/// The marks of one SVG in a box `width` pixels wide that say something.
fn said(svg: &[Tag], width: f64) -> Vec<Mark> {
    let mut marks = marks(svg, "", width);
    marks.retain(|m| !m.title.is_empty());
    marks
}

fn words(tags: &[Tag]) -> String {
    tags.iter().map(|t| t.text.as_str()).collect()
}

/// An axis up to the last closed day.
fn dates(from: u64, to: u64) -> Period {
    Period {
        from,
        to,
        is_last: true,
    }
}

fn window(t_from: u64, t_to: u64, status: Status) -> Window {
    Window {
        t_from,
        t_to,
        status,
    }
}

/// The bands of one relay over 2025, with a time that was never asked.
fn year_of_bands() -> String {
    const FROM: u64 = 1_735_689_600; // 2025-01-01
    let at = |day: u64| FROM + day * DAY;
    // 31 + 28 days to 1 March, 31 more to 1 April, 30 + 31 + 30 more to 1 July, 31 + 31 + 30 more to 1 October
    let req = [
        window(at(0), at(59), Status::Ok),
        window(at(59), at(90), Status::Interrupted),
        window(at(181), at(273), Status::Refused),
        window(at(273), at(365), Status::Ok),
    ];
    let neg = [
        window(at(0), at(59), Status::Interrupted),
        window(at(59), at(90), Status::NoCredit),
        window(at(90), at(365), Status::Open),
    ];
    let band = |method, windows, covered| Band::of_method(None, method, windows, covered);
    let given = [
        band(Method::Req, req.as_slice(), 0.4137),
        band(Method::Neg, neg.as_slice(), 0.0),
    ];
    bands(&frame("b"), dates(at(0), at(365)), &given)
}

// Property: each span of a band has a row with its method, its window and its result, each row its span at the place
// of its window, and a time that no session asked for is the hatch with its words. Source of truth: the windows of the
// fixture and the lengths of the months of 2025, counted by hand.
#[test]
fn bands_table_twin() {
    let found = tags(year_of_bands().as_str());
    let rows = table(&found);
    // the days of the year at which each row starts and ends; under a pointer stand the first and the last day of it
    let expected = [
        ("history", "2025-01-01", "2025-03-01", "ok", 0.0, 59.0),
        (
            "history",
            "2025-03-01",
            "2025-04-01",
            "interrupted",
            59.0,
            90.0,
        ),
        ("history", "2025-04-01", "2025-07-01", NEVER, 90.0, 181.0),
        (
            "history",
            "2025-07-01",
            "2025-10-01",
            "refused",
            181.0,
            273.0,
        ),
        ("history", "2025-10-01", "2026-01-01", "ok", 273.0, 365.0),
        (
            "comparison of ids",
            "2025-01-01",
            "2025-03-01",
            "interrupted",
            0.0,
            59.0,
        ),
        (
            "comparison of ids",
            "2025-03-01",
            "2025-04-01",
            "no credit given",
            59.0,
            90.0,
        ),
        (
            "comparison of ids",
            "2025-04-01",
            "2026-01-01",
            "still running",
            90.0,
            365.0,
        ),
    ];
    let midnight = |day: &str| format!("{day} 00:00:00");
    let printed: Vec<Vec<String>> = expected
        .iter()
        .map(|(method, from, to, result, ..)| {
            vec![
                (*method).to_owned(),
                midnight(from),
                midnight(to),
                (*result).to_owned(),
            ]
        })
        .collect();
    assert_eq!(rows, printed);

    let drawings: Vec<&[Tag]> = svgs(&found)
        .into_iter()
        .filter(|svg| svg[0].is("ch-band"))
        .collect();
    assert_eq!(drawings.len(), 2);
    for (drawing, method) in drawings.iter().zip(["history", "comparison of ids"]) {
        let rows: Vec<_> = expected.iter().filter(|row| row.0 == method).collect();
        for width in [160.0, 960.0] {
            let place = |day: f64| day / 365.0 * width;
            let marks = marks(drawing, "", width);
            let targets = hits(drawing);
            assert_eq!(targets.len(), rows.len(), "{method}");
            for (hit, (_, from, to, result, first, last)) in targets.iter().zip(&rows) {
                let words = format!(
                    "{method} · {result} · {} to {}",
                    said_day(from),
                    said_day(&day_before(to))
                );
                assert_eq!(hit.words, words);
                let start = along(hit.target, "x", width);
                let end = start + along(hit.target, "width", width);
                assert!(
                    near(start, place(*first), 0.02) && near(end, place(*last), 0.02),
                    "{words}: {start} to {end}"
                );
                let class = match (*result, method) {
                    ("ok", _) => "cell-full",
                    (NEVER, _) => "hatchbox",
                    ("still running", _) => "band-out",
                    (_, "comparison of ids") if *result != "no credit given" => "cell-ring",
                    // and the stretch of a NIP-77 session whose visit ended before its window
                    _ => "cell-halffill",
                };
                // from its first pixel to its last one; a path gives its places in thousandths of the band
                let off = width / 2_000.0 + 0.01;
                for x in [
                    place(*first) + off,
                    place(f64::midpoint(*first, *last)),
                    place(*last) - off,
                ] {
                    assert_eq!(seen_at(&marks, x).class, class, "{words}, {x}");
                }
            }
        }
        let title = drawing.iter().find(|t| t.name == "title").unwrap();
        let times = match method {
            "history" => "covered: 151 days · covered up to a point: 123 days · not asked: 91 days",
            _ => {
                "covered up to a point: 31 days · covers nothing: 59 days · still running: 275 days"
            }
        };
        assert_eq!(title.text, times);
    }
    // the lines of the years stand once, and each band shows them: a copy has the class of its own, no rule reaches into it
    let years = |name: &str| {
        found
            .iter()
            .filter(|t| t.name == name && t.is("yr"))
            .count()
    };
    assert_eq!((years("g"), years("use")), (1, drawings.len() - 1));
    let text = words(&found);
    assert!(
        text.contains("41.4\u{a0}% of the asked time covered")
            && text.contains("0\u{a0}% of the asked time covered")
    );
    assert_eq!(
        key(&found),
        pairs_of(&[
            ("cell-full", "covered"),
            ("cell-half", "covered up to a point"),
            ("cell-ring", "covers nothing"),
            ("band-out", "still running"),
            ("hatchbox", NEVER),
        ])
    );
    for year in ["2025-01", "2025-07"] {
        assert!(
            found.iter().any(|t| t.is("tick") && t.text == year),
            "{year}"
        );
    }
}

/// The mark that a reader sees at `x`.
pub(crate) fn seen_at(marks: &[Mark], x: f64) -> &Mark {
    let mut over = marks.iter().rev();
    over.find(|m| m.at[0].0 <= x && x <= m.at[1].0).unwrap()
}

// Property: a relay that was never asked is one hatch; windows that overlap show what covers the time; a window outside
// the axis or with no length has no mark and no row; a gap of one second in six years is seen and hides no window beside
// it; a window under a pixel is in the title alone; the rest of the last closed day is no hole; and a list with no band
// says so. Source of truth: the two rules of docs/spec/data.md#sessions, "a gap is unknown" and "only `ok` covers".
#[test]
fn bands_of_odd_windows() {
    const FROM: u64 = 1_577_836_800; // 2020-01-01
    let at = |day: u64| FROM + day * DAY;
    let draw = |axis: Period, windows: &[Window]| {
        let band = Band::of_method(Some(ONION), Method::Req, windows, 0.5);
        let lines = band_lines(&frame("b"), axis, &[band], None);
        let line = tags(lines.lines[0].as_str());
        let title = line.iter().find(|t| t.name == "title").unwrap();
        (
            marks(&line, "", 160.0),
            table(&tags(lines.numbers.as_str())),
            title.text.clone(),
        )
    };
    // 2,000 days are 160 px, 12.5 days each
    let axis = dates(at(0), at(2000));
    let (marks, rows, title) = draw(axis, &[]);
    assert_eq!(rows.len(), 1);
    assert!(marks.iter().all(|m| m.class == "hatchbox"), "{marks:?}");
    assert_eq!((marks[0].at[0].0, marks[0].at[1].0), (0.0, 160.0));
    assert_eq!((rows[0][0].as_str(), rows[0][4].as_str()), (ONION, NEVER));
    assert_eq!(title, "not asked: 2,000 days");

    let (marks, rows, _) = draw(
        axis,
        &[
            window(at(0), at(1000), Status::Refused),
            window(at(400), at(600), Status::Ok),
            window(at(900), at(2000), Status::Ok),
            window(at(2000), at(2100), Status::Ok),
            window(at(700), at(700), Status::RefusedSize),
            window(FROM - DAY, FROM, Status::Ok),
        ],
    );
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row[4] != NEVER));
    assert_eq!(seen_at(&marks, 40.0).class, "cell-full");
    assert_eq!(seen_at(&marks, 20.0).class, "cell-halffill");
    assert_eq!(seen_at(&marks, 75.0).class, "cell-full");

    // a hole of a second, and one of 1.2 px, which has a piece of its own
    for (until, words) in [(at(1000) + 1, "1 second"), (at(1015), "15 days")] {
        let (marks, rows, title) = draw(
            axis,
            &[
                window(at(0), at(1000), Status::Ok),
                window(until, at(2000), Status::Ok),
            ],
        );
        assert_eq!(rows[1][4], NEVER);
        let words = format!(" · not asked: {words}");
        assert!(title.ends_with(&words), "{title}");
        assert_eq!(seen_at(&marks, 80.5).class, "hatchbox", "{words}");
        // the covered time leaves 2 px free, and the ground under it 12 px of the hatch
        for (class, wide) in [("cell-full", 2.0), ("plate", 12.0)] {
            let own: Vec<&Mark> = marks.iter().filter(|m| m.class == class).collect();
            assert_eq!(own.len(), 2, "{class}");
            let free = own[1].at[0].0 - own[0].at[1].0;
            assert!(near(free, wide, 0.2), "{words}, {class}: {free}");
        }
    }

    // 40 days are 3.2 px, between a hole of one second and the rest of the last day; one day is under a pixel
    let last = [
        window(at(0), at(1960) - 1, Status::Ok),
        window(at(1960), at(2000) - 800, Status::Refused),
    ];
    let one = [window(at(1000), at(1001), Status::Ok)];
    let until = Period {
        is_last: false,
        ..axis
    };
    for (axis, windows, x, class) in [
        (axis, &last[..], 156.8, "hatchbox"),
        (axis, &last, 158.5, "cell-halffill"),
        (axis, &last, 159.9, "cell-halffill"),
        // the same hole before a day that the reader chose
        (until, &last, 159.0, "hatchbox"),
        (axis, &one, 80.0, "hatchbox"),
        // half of a band is a hole, also where it is the rest of a day
        (dates(at(1000), at(1002)), &one, 120.0, "hatchbox"),
    ] {
        let (marks, ..) = draw(axis, windows);
        assert_eq!(seen_at(&marks, x).class, class, "{x}");
    }
    let (_, _, title) = draw(axis, &one);
    assert_eq!(title, "covered: 24 hours · not asked: 1,999 days");
    // the rest of the last day adds no time to the window before it
    let short = [
        window(at(0), at(1999), Status::Ok),
        window(at(1999), at(1999) + 11, Status::Interrupted),
    ];
    let (.., title) = draw(axis, &short);
    let words = "covered: 1,999 days · covered up to a point: 11 seconds";
    assert_eq!(title, words);

    for (axis, given) in [(dates(at(0), at(9)), 0), (dates(at(9), at(9)), 1)] {
        let band = Band::of_method(None, Method::Req, &[], 0.0);
        let found = tags(bands(&frame("b"), axis, &vec![band; given]).as_str());
        assert!(found.iter().any(|t| t.text == "Nothing to draw."));
        assert!(found.iter().all(|t| t.name != "svg" && t.name != "table"));
    }
}

// Property: windows under a pixel are joined into pieces in the look that holds the most of their time: days that are
// covered every second time have half of their pixels covered, and eleven seconds have none and are in the title. With less
// room the pieces are longer, but months keep their pixels, and no band has a look that its windows do not have. Under a
// pointer the widest windows have their words, as many as there is room for, and a band with fewer leaves its room to the
// others. Source of truth: the days and the windows, counted by hand, and the bytes of the lines.
#[test]
fn bands_of_many_windows() {
    const FROM: u64 = 1_577_836_800; // 2020-01-01
    let at = |day: u64| FROM + day * DAY;
    let axis = dates(at(0), at(2000));
    let band = |windows| Band::of_method(Some(ONION), Method::Req, windows, 0.5);
    let bytes = |lines: &[Html]| -> usize { lines.iter().map(|l| l.as_str().len()).sum() };
    // the pixels of a band in a look: what is seen in the middle of each quarter of one
    let pixels = |line: &Html, class: &str, range: std::ops::Range<u16>| -> f64 {
        let marks = marks(&tags(line.as_str()), "", 160.0);
        let quarters = (range.start * 4..range.end * 4).map(|q| f64::from(q) / 4.0 + 0.125);
        let own = quarters.filter(|x| seen_at(&marks, *x).class == class);
        own.map(|_| 0.25).sum()
    };

    // 500 days that are covered, 1,000 of which every second one is, and 500 that nobody asked for
    let of_days = |day: u64| {
        let is_ok = day < 500 || day.is_multiple_of(2);
        let status = if is_ok { Status::Ok } else { Status::Saturated };
        window(at(day), at(day + 1), status)
    };
    let of_days: Vec<Window> = (0..1500).map(of_days).collect();
    for room in [None, Some(700)] {
        let lines = band_lines(&frame("b"), axis, &[band(&of_days)], room);
        assert_eq!(table(&tags(lines.numbers.as_str())).len(), 1501);
        let line = &lines.lines[0];
        assert_eq!(pixels(line, "cell-full", 0..40), 40.0, "{room:?}");
        assert_eq!(pixels(line, "hatchbox", 120..160), 40.0, "{room:?}");
        let half = ["cell-full", "cell-halffill"].map(|class| pixels(line, class, 40..120));
        // with the same time in both looks a piece says the less
        let least = if room.is_none() { 20.0 } else { 0.0 };
        assert!((least..60.0).contains(&half[0]), "{room:?}: {half:?}");
        assert_eq!(half[0] + half[1], 80.0, "{room:?}");
    }

    // eleven seconds that were read up to a point, in years that are covered
    let mut seconds = Vec::new();
    for k in 0..11 {
        let end = at((k + 1) * 180);
        seconds.push(window(at(k * 180), end - 1, Status::Ok));
        seconds.push(window(end - 1, end, Status::Saturated));
    }
    seconds.push(window(at(1980), at(2000), Status::Ok));
    for n in [1, 20] {
        let lines = band_lines(&frame("b"), axis, &vec![band(&seconds); n], None);
        for line in &lines.lines {
            assert_eq!(pixels(line, "cell-full", 0..160), 160.0);
            let line = tags(line.as_str());
            let title = line.iter().find(|t| t.name == "title").unwrap();
            let words = "covered: 2,000 days · covered up to a point: 11 seconds";
            assert_eq!(title.text, words);
        }
    }

    // 25 windows that were asked in vain, with a time that nobody asked for after each: nothing is covered in any part
    let in_vain = |k: u64| window(at(k * 80), at(k * 80 + 40), Status::RefusedAuth);
    let in_vain: Vec<Window> = (0..25).map(in_vain).collect();
    // 30 windows of 60 days, the next one always of another status, with a hole of 6 days before each
    let statuses = [Status::Ok, Status::Interrupted, Status::RefusedAuth];
    let mixed = |k: u64| {
        let status = statuses[usize::try_from(k).unwrap() % 3];
        window(at(k * 66 + 6), at((k + 1) * 66), status)
    };
    let mixed: Vec<Window> = (0..30).map(mixed).collect();
    // 100 days that are covered, 50 that nobody asked for, 50 that stopped and 130 that nobody asked for, six times
    let long = |k: u64| {
        let [ok, stopped] = [at(k * 330), at(k * 330 + 150)];
        [
            window(ok, ok + 100 * DAY, Status::Ok),
            window(stopped, stopped + 50 * DAY, Status::Interrupted),
        ]
    };
    let long: Vec<Window> = (0..6).flat_map(long).collect();
    // a page with no room left has the same pixels in each look, 12.5 days each
    for room in [Some(0), None] {
        let lines = band_lines(&frame("b"), axis, &vec![band(&long); 20], room).lines;
        for (class, wide) in [
            ("cell-full", 48.0),
            ("cell-halffill", 24.0),
            ("hatchbox", 88.0),
        ] {
            let own = pixels(&lines[7], class, 0..160);
            assert!(near(own, wide, 2.0), "{room:?}, {class}: {own}");
        }
    }
    for room in [40_000, 60_000] {
        for windows in [&in_vain, &mixed, &of_days, &seconds] {
            let lines = band_lines(&frame("b"), axis, &vec![band(windows); 20], Some(room)).lines;
            assert!(bytes(&lines) <= room, "{room}: {}", bytes(&lines));
        }
        let lines = band_lines(&frame("b"), axis, &vec![band(&in_vain); 20], Some(room)).lines;
        for class in ["cell-full", "cell-half", "cell-halffill"] {
            assert_eq!(pixels(&lines[7], class, 0..160), 0.0, "{room}, {class}");
        }
    }
    let lines = band_lines(&frame("b"), axis, &vec![band(&in_vain); 20], Some(60_000)).lines;
    // 40 of each 80 days, 80 of the 160 pixels
    assert!(near(pixels(&lines[7], "hatchbox", 0..160), 80.0, 4.0));

    // `n` windows of 60 days, the last one of so many times 60
    let of = |n: u64, last: u64| -> Vec<Window> {
        let month = |k: u64| window(at(k * 60), at((k + 1) * 60), Status::Interrupted);
        let last = window(
            at((n - 1) * 60),
            at((n - 1 + last) * 60),
            Status::Interrupted,
        );
        (0..n - 1).map(month).chain([last]).collect()
    };
    // 30 windows of one width, and 29 of which the last one is twice as wide
    let (one, even, odd) = (of(1, 30), of(30, 1), of(29, 2));
    let given = [&one, &even, &odd, &even, &even].map(|windows| band(windows));
    let room = 20_000;
    let lines = band_lines(&frame("b"), dates(at(0), at(1800)), &given, Some(room)).lines;
    let words: Vec<Vec<String>> = lines
        .iter()
        .map(|line| under_a_pointer(&tags(line.as_str())))
        .collect();
    let each: Vec<usize> = words.iter().map(Vec::len).collect();
    assert!(each[0] == 1 && (5..29).contains(&each[1]), "{each:?}");
    assert!(each[1..].iter().all(|n| *n == each[1]), "{each:?}");
    assert!(bytes(&lines) <= room, "{}", bytes(&lines));
    let wide = words[2].last().unwrap();
    assert!(wide.ends_with("7 August 2024 to 4 December 2024"), "{wide}");
}

fn arrival(relay: &str, method: Method, delay_ms: i64) -> Arrival<'_> {
    Arrival {
        relay,
        presence: "served",
        method,
        way: method.as_str().to_owned(),
        first_seen_ms: 1_795_874_591_000 + delay_ms,
        delay_ms: (method == Method::Live).then_some(delay_ms),
    }
}

/// The dots of a timeline: the host of each, which stands beside its track, and its place as a part of the axis.
fn dots(tags: &[Tag], form: &str) -> Vec<(String, f64)> {
    let form = of_form(tags, form);
    let hosts = form.iter().filter(|t| t.name == "text" && t.is("lab"));
    let places = form
        .windows(2)
        .filter(|two| two[0].name == "svg" && two[1].name == "circle");
    let places: Vec<f64> = places.map(|two| along(&two[0], "x", 1.0)).collect();
    let hosts: Vec<String> = hosts.map(|t| t.text.clone()).collect();
    assert_eq!(hosts.len(), places.len());
    hosts.into_iter().zip(places).collect()
}

/// The ticks of the axis under the first drawing of a form: the words of each, and its place as a part of the axis.
fn ticks_under(tags: &[Tag], form: &str) -> Vec<(String, f64)> {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    let form = tags[from..].iter().take_while(|t| t.name != "/div");
    form.filter(|t| t.name == "text" && t.is("tick") && t.get("dx") != Some("-8"))
        .map(|t| (t.text.clone(), along(t, "x", 1.0)))
        .collect()
}

// Property: each live sighting has one mark at its delay after `created_at` on a log axis with ticks at 1 s, 1 min, 1 h
// and 1 d, and a `req` or `neg` sighting has a row and no mark. Source of truth: docs/spec/web.md#event, and the
// logarithm of the delay, computed here.
#[test]
fn timeline_live_only() {
    let live = [
        ("wss://a.example", 1_000, "< 2\u{a0}s"),
        ("wss://b.example", 41_000, "41\u{a0}s"),
        ("wss://c.example", 60_000, "1\u{a0}min"),
        ("wss://d.example", 3_600_000, "1\u{a0}h"),
        ("wss://e.example", 33_120_000, "9\u{a0}h 12\u{a0}min"),
        ("wss://f.example", 86_400_000, "24\u{a0}h"),
    ];
    let mut given: Vec<Arrival<'_>> = live
        .iter()
        .map(|(relay, delay, _)| arrival(relay, Method::Live, *delay))
        .collect();
    given.insert(2, arrival("wss://history.example", Method::Req, 9_000_000));
    given.push(arrival("wss://listed.example", Method::Neg, 9_000_000));
    let found = tags(timeline(&frame("t"), 1_795_874_591, &given).as_str());

    let place = |s: f64| (1.0 + s / 0.1).log10() / (1.0 + 86_400.0 / 0.1_f64).log10();
    for form in ["chart-w", "chart-n"] {
        let dots = dots(&found, form);
        assert_eq!(dots.len(), live.len(), "{form}");
        for ((relay, x), (name, delay, _)) in dots.iter().zip(live) {
            let s = f64::from(i32::try_from(delay).unwrap()) / 1000.0;
            assert_eq!(relay, name.strip_prefix("wss://").unwrap());
            assert!(near(*x, place(s), 1e-5), "{form} {relay}: {x}");
        }
        let ticks = ticks_under(&found, form);
        let named = [
            ("1 s", 1.0),
            ("1 min", 60.0),
            ("1 h", 3_600.0),
            ("1 d", 86_400.0),
        ];
        assert_eq!(ticks.len(), named.len(), "{ticks:?}");
        for ((words, x), (name, s)) in ticks.iter().zip(named) {
            assert_eq!(words, name);
            assert!(near(*x, place(s), 1e-5), "{form} {name}: {x}");
        }
    }
    assert!(words(&found).contains("log scale"));

    let rows = table(&found);
    assert_eq!(rows.len(), given.len());
    for (row, sighting) in rows.iter().zip(&given) {
        assert_eq!(
            (row[0].as_str(), row[1].as_str()),
            (sighting.relay, "served")
        );
        assert_eq!(row[2], sighting.method.as_str());
        let after = match sighting.method {
            Method::Req => "found by history",
            Method::Neg => "listed by NIP-77",
            _ => live.iter().find(|(name, ..)| *name == row[0]).unwrap().2,
        };
        assert_eq!(row[4], after);
    }
    assert_eq!(rows[1][3], "2026-11-28 14:03:52.000");
}

// Property: a delay under 2 s has one place, a sighting later than a day has its mark on an axis that goes on, one
// before `created_at` stands at the start with a minus, of 500 sightings each has a mark on its place or less than half a
// percent of the axis from it, in a drawing that stays short, with the first ten in the numbers, and
// an event with no live sighting has no axis. Source of truth: "under 2 s is one value" of docs/spec/api.md#conventions
// and the page limit of the resource.
#[test]
fn timeline_of_odd_delays() {
    let draw = |given: &[Arrival<'_>]| tags(timeline(&frame("t"), 1_795_874_591, given).as_str());
    let given = [
        arrival("wss://a.example", Method::Live, 0),
        arrival("wss://b.example", Method::Live, 1_999),
        arrival("wss://c.example", Method::Live, -1_999),
        arrival("wss://d.example", Method::Live, -3_600_000),
        arrival("wss://e.example", Method::Live, 400 * 86_400_000),
    ];
    let found = draw(&given);
    let places = dots(&found, "chart-w");
    assert!(places[0].1 == places[1].1 && places[1].1 == places[2].1 && places[0].1 > 0.0);
    assert_eq!(places[3].1, 0.0);
    let ticks = ticks_under(&found, "chart-w");
    assert_eq!(ticks[4], ("10 y".to_owned(), 1.0));
    assert!(ticks[3].1 < places[4].1 && places[4].1 < 1.0);
    let rows = table(&found);
    assert_eq!(
        (rows[2][4].as_str(), rows[3][4].as_str()),
        ("< 2\u{a0}s", "−1\u{a0}h")
    );

    let many: Vec<Arrival<'_>> = (0..500)
        .map(|i| arrival("wss://many.example", Method::Live, i * 1_000))
        .collect();
    let found = draw(&many);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let rug = marks(&found, form, width);
        let rug = rug.iter().filter(|m| m.class.starts_with("line"));
        let (own, shared) = (dots(&found, form).len(), rug.count());
        assert!(
            own == 10 && (50..=250).contains(&shared),
            "{form}: {own}, {shared}"
        );
        let from = found.iter().position(|t| t.is(form)).unwrap();
        let svg = found[from..].iter().find(|t| t.name == "svg").unwrap();
        assert!(svg.px("height") < 1_100.0, "{form}");
    }
    assert!(words(&found).contains("490 more sightings"));
    assert_eq!(table(&found).len(), 10);

    let found = draw(&[arrival("wss://a.example", Method::Req, 0)]);
    assert!(found.iter().any(|t| t.text == "Nothing to draw."));
    assert!(found.iter().all(|t| t.name != "circle"));
}

fn day(day: &str, counts: [u32; 5], medians: Option<(u64, u64)>) -> Day<'_> {
    let [answered, limited, refused, failed, unknown] = counts;
    Day {
        day,
        answered,
        limited,
        refused,
        failed,
        unknown,
        open_p50_ms: medians.map(|(open, _)| open),
        read_p50_ms: medians.map(|(_, read)| read),
    }
}

const WEEK: [&str; 7] = [
    "2026-11-28",
    "2026-11-29",
    "2026-11-30",
    "2026-12-01",
    "2026-12-02",
    "2026-12-03",
    "2026-12-04",
];

/// A week of 288 rounds a day from 2026-11-28, day 20,785 since 1970-01-01: no round on its fourth day.
fn week() -> Vec<Day<'static>> {
    vec![
        day(WEEK[0], [288, 0, 0, 0, 0], Some((80, 120))),
        day(WEEK[1], [144, 72, 40, 32, 0], Some((90, 140))),
        day(WEEK[2], [0, 0, 0, 288, 0], None),
        day(WEEK[4], [287, 0, 0, 1, 0], Some((85, 130))),
        day(WEEK[5], [0, 0, 0, 0, 0], None),
        day(WEEK[6], [280, 0, 0, 0, 8], Some((99, 133))),
    ]
}

/// The rounds of each day of `even_week`.
const ROUNDS: [f64; 7] = [288.0, 288.0, 288.0, 0.0, 288.0, 288.0, 200.0];

/// A week in which each outcome of a day has room for its share, two days with unknown rounds beside each other.
fn even_week() -> Vec<Day<'static>> {
    vec![
        day(WEEK[0], [288, 0, 0, 0, 0], Some((80, 120))),
        day(WEEK[1], [144, 72, 36, 36, 0], Some((90, 140))),
        day(WEEK[2], [0, 0, 0, 288, 0], None),
        day(WEEK[4], [120, 30, 40, 50, 48], Some((85, 130))),
        day(WEEK[5], [100, 0, 0, 0, 188], Some((85, 130))),
        day(WEEK[6], [20, 40, 100, 40, 0], Some((99, 133))),
    ]
}

/// What a reader sees of each of the `n` days of a strip, from the top down: the marks, and of a hatch the part that no
/// later mark covers. They fill the 40 px of a day with no place between them, and are the same at the middle of the
/// column and at both of its sides.
fn seen_days(svg: &[Tag], width: f64, n: u32) -> Vec<Vec<Mark>> {
    let plot = width - f64::from(svg[0].padding("pl-") + svg[0].padding("pr-"));
    let marks = marks(&at_rest(svg.to_vec()), "", width);
    let seen_at = |k: u32, side: f64| -> Vec<Mark> {
        let x = (f64::from(k) + 0.5 + side) / f64::from(n) * plot;
        let there = marks.iter().filter(|m| m.at[0].0 <= x && x <= m.at[1].0);
        let mut there: Vec<Mark> = there.cloned().collect();
        for i in 0..there.len() {
            let (hatches, over) = there.split_at_mut(i + 1);
            let hatch = &mut hatches[i];
            for over in over.iter().filter(|m| m.class != "hatchbox") {
                if hatch.class == "hatchbox" && over.at[0].1 < hatch.at[1].1 {
                    let to_its_foot = over.class != "plate" || over.at[1].1 > hatch.at[1].1 - 0.05;
                    assert!(to_its_foot, "{hatch:?} under {over:?}");
                    hatch.at[1].1 = over.at[0].1;
                }
            }
        }
        there.retain(|m| m.class != "plate" && m.at[1].1 > m.at[0].1 + 0.05);
        there.sort_by(|a, b| {
            let top = a.at[0].1.total_cmp(&b.at[0].1);
            top.then(a.title.is_empty().cmp(&b.title.is_empty()))
        });
        // the pixels under a narrow hatch are one hatch with it
        there.dedup_by(|under, own| {
            under.title.is_empty()
                && (&under.class, under.at[0].1, under.at[1].1)
                    == (&own.class, own.at[0].1, own.at[1].1)
        });
        let joined = there
            .windows(2)
            .all(|two| near(two[0].at[1].1, two[1].at[0].1, 0.05));
        let high: f64 = there.iter().map(|m| m.at[1].1 - m.at[0].1).sum();
        let titled = there.iter().all(|m| !m.title.is_empty());
        // a day with no round is an empty place
        let whole = there.is_empty() || near(high, 40.0, 0.05);
        assert!(
            joined && titled && whole,
            "day {k} of {n} at {x} of {width} px: {there:?}"
        );
        there
    };
    let of = |k| {
        let [left, seen, right] = [-0.3, 0.0, 0.3].map(|side| seen_at(k, side));
        assert_eq!(left, seen, "day {k} of {n} in {width} px");
        assert_eq!(right, seen, "day {k} of {n} in {width} px");
        seen
    };
    (0..n).map(of).collect()
}

// Property: a day with no round is an empty place with "census stopped: unknown", in the drawing and in the table, and never
// the colour of a failed one; a day whose rounds failed has that colour over its whole height. Source of truth:
// docs/spec/web.md#relay and the days of the fixture.
#[test]
fn health_strip_stopped_is_empty() {
    let stopped = "census stopped: unknown";
    let relay = Health {
        relay: "wss://relay.damus.io",
        days: week(),
    };
    let found = tags(health_strip(&frame("h"), 20_785, 7, &[relay]).as_str());
    let rows = table(&found);
    assert_eq!(rows.len(), 7);
    assert_eq!(
        rows[1][1..],
        [
            "288",
            "144",
            "72",
            "40",
            "32",
            "0",
            "90\u{a0}ms",
            "140\u{a0}ms"
        ]
    );
    let high = |m: &Mark| m.at[1].1 - m.at[0].1;
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let from = found.iter().position(|t| t.is(form)).unwrap();
        let strip = svgs(&found[from..])[0];
        assert!(strip[0].is("ch-rh"));
        let days = seen_days(strip, width, 7);
        for ((k, day), marks) in WEEK.iter().enumerate().zip(&days) {
            if k == 3 || k == 5 {
                assert_eq!(rows[k], [*day, stopped]);
                assert!(marks.is_empty(), "{marks:?}");
            } else {
                assert!(!marks.is_empty());
            }
        }
        let classes =
            |k: usize| -> Vec<&str> { days[k].iter().map(|m| m.class.as_str()).collect() };
        assert_eq!(classes(1), ["seg-fail", "seg-ref", "seg-lim", "seg-ans"]);
        assert_eq!(classes(2), ["seg-fail"]);
        // the one failed round of 288 is seen, and the 8 unknown ones of 288
        assert_eq!(classes(4), ["seg-fail", "seg-ans"]);
        assert!(near(high(&days[4][0]), 2.0, 0.05));
        assert_eq!(classes(6), ["hatchbox", "seg-ans"]);
        assert_eq!(days[6][0].title, "unknown rounds · 2026-12-04");
        assert!(near(high(&days[6][0]), 4.0, 0.05));
    }
    // two such days: the words over the second one have no room in a narrow box, so they stand under it with their day
    let under = |form: &str| {
        let form = of_form(&found, form);
        let under = form.iter().filter(|t| t.text.starts_with("No number: "));
        under.map(|t| t.text.clone()).collect::<Vec<_>>()
    };
    let second = format!("No number: 3 December 2026 ({stopped})");
    assert_eq!(
        (under("chart-w").len(), under("chart-n")),
        (0, vec![second])
    );
    assert_eq!(
        key(&found)[..5],
        pairs_of(&[
            ("seg-ans", "answered"),
            ("seg-lim", "limited"),
            ("seg-ref", "refused"),
            ("seg-fail", "failed"),
            ("hatchbox", "unknown"),
        ])
    );
    let heads = found.iter().filter(|t| t.name == "th");
    let heads: Vec<&str> = heads.map(|t| t.text.as_str()).collect();
    assert_eq!(
        heads[2..7],
        ["Answered", "Limited", "Refused", "Failed", "Unknown"]
    );
    assert!(
        texts(&found, "chart-w", 720.0)
            .iter()
            .any(|(.., text)| text == "280 of 288 answered")
    );
    // the medians have the same empty places, and another word where the day had rounds
    let lines = marks(&found, "chart-w", 720.0);
    let lines = lines.iter().filter(|m| m.class.starts_with("line")).count();
    assert_eq!(lines, 2 * 3);
    assert!(words(&found).contains("no time measured"));
}

// Property: a relay that never answered has no axis of times; relays under each other have each day at one place; a
// list with no relay and a time with no day say so. Source of truth: "unknown is not zero" (docs/spec/web.md#states),
// and the places of the days of the first strip.
#[test]
fn health_of_odd_relays() {
    let refused: Vec<Day<'_>> = WEEK.iter().map(|d| day(d, [0, 0, 4, 0, 0], None)).collect();
    let relays = [
        Health {
            relay: "wss://relay.damus.io",
            days: week(),
        },
        Health {
            relay: ONION,
            days: refused.clone(),
        },
        Health {
            relay: "wss://none.example",
            days: Vec::new(),
        },
    ];
    let found = tags(health_strip(&frame("h"), 20_785, 7, &relays[1..2]).as_str());
    assert!(!found.iter().any(|t| t.is("line")));
    assert!(
        ticks_under(&found, "chart-w")
            .iter()
            .any(|(day, _)| day == "28 Nov")
    );
    assert_eq!(table(&found)[0][1..3], ["4", "0"]);

    // times whose ticks are thousands say so, as in the other forms
    let slow = Health {
        relay: ONION,
        days: WEEK[..2]
            .iter()
            .map(|of| day(of, [9, 0, 0, 0, 0], Some((900, 30_000))))
            .collect(),
    };
    let slow = health_strip(&frame("h"), 20_785, 7, &[slow]);
    assert!(slow.as_str().contains("in ms; k is a thousand"));

    let found = tags(health_strip(&frame("h"), 20_785, 7, &relays).as_str());
    let strips: Vec<&[Tag]> = svgs(&found)
        .into_iter()
        .filter(|svg| svg[0].is("ch-rh"))
        .collect();
    assert_eq!(strips.len(), 3);
    // the days with a round start at the same places
    let places = |svg: &[Tag]| -> Vec<f64> {
        let mut places: Vec<f64> = marks(svg, "", 720.0)
            .iter()
            .filter(|m| m.class.starts_with("seg-"))
            .map(|m| m.at[0].0)
            .collect();
        places.sort_by(f64::total_cmp);
        places.dedup();
        places
    };
    let (first, second) = (places(strips[0]), places(strips[1]));
    assert_eq!((first.len(), second.len()), (5, 7));
    assert!(
        first
            .iter()
            .all(|x| second.iter().any(|other| near(*x, *other, 0.01)))
    );
    // the relay with no round has no mark, and the words of its empty place in the middle of it
    assert!(said(strips[2], 720.0).is_empty());
    assert!(
        strips[2]
            .iter()
            .any(|t| t.text == "census stopped: unknown")
    );
    // the days of the first one have no room for them
    let under = "An empty place has no number: census stopped: unknown";
    assert!(found.iter().any(|t| t.text == under), "{}", words(&found));
    let days = svgs(&found);
    let days = days.iter().find(|svg| svg[0].is("ch-yticks")).unwrap();
    assert!(days.iter().any(|t| t.text == "28 Nov"));
    let rows = table(&found);
    // the seven days of the relay with no round have one reason, so they are one row
    assert_eq!(rows.len(), 15);
    assert_eq!(rows[7][0], ONION);
    assert_eq!(
        rows[14],
        [
            "wss://none.example",
            "2026-11-28 to 2026-12-04",
            "census stopped: unknown"
        ]
    );

    for (n, relays) in [(0, &relays[..]), (7, &[])] {
        let found = tags(health_strip(&frame("h"), 20_785, n, relays).as_str());
        assert!(found.iter().any(|t| t.text == "Nothing to draw."));
    }
}

// Property: in a box of any width, the hatch of a day covers the column of that day, at the first and the last place of
// the strip and beside another one too, and over a day with no round stands nothing. Source of truth: the days of the fixture, of which four have 144 unknown rounds
// of 288, or no round.
#[test]
fn health_hatches_cover_their_days() {
    const ODD: [usize; 4] = [0, 10, 11, 29];
    let names: Vec<String> = (20_785..20_815).map(fmt::day).collect();
    let days = |odd: Option<[u32; 5]>| -> Vec<Day<'_>> {
        let days = names.iter().enumerate().filter_map(|(k, name)| {
            let counts = match ODD.contains(&k) {
                true => odd?,
                false => [288, 0, 0, 0, 0],
            };
            Some(day(name, counts, None))
        });
        days.collect()
    };
    for (days, class) in [
        (
            days(Some([144, 0, 0, 0, 144])),
            &["hatchbox", "seg-ans"][..],
        ),
        (days(None), &[]),
    ] {
        let relays = vec![
            Health {
                relay: "wss://a.example",
                days,
            };
            2
        ];
        let draw = |relays| tags(health_strip(&frame("h"), 20_785, 30, relays).as_str());
        let (one, two) = (draw(&relays[..1]), draw(&relays));
        // one relay has a form for a box of up to 720 px and one for a wider box, two have one for all
        let form = |name: &str| {
            let from = one.iter().position(|t| t.is(name)).unwrap();
            svgs(&one[from..])[0]
        };
        let strip = svgs(&two).into_iter().find(|svg| svg[0].is("ch-rh"));
        for (svg, widths) in [
            (form("chart-n"), &[236.0, 330.0, 640.0, 719.0][..]),
            (form("chart-w"), &[720.0, 900.0]),
            (strip.unwrap(), &[236.0, 330.0, 640.0, 900.0]),
        ] {
            // the lines of two hatches over each other are the same ones: a shift moves them by whole steps
            let step = svg.iter().find(|t| t.name == "pattern").unwrap();
            for shift in svg.iter().filter_map(|t| t.get("transform")) {
                let shift = shift.split(['(', ' ']).nth(1).unwrap();
                assert_eq!(number(shift) % step.px("width"), 0.0, "{shift}");
            }
            for width in widths {
                for (k, marks) in seen_days(svg, *width, 30).iter().enumerate() {
                    let classes: Vec<&str> = marks.iter().map(|m| m.class.as_str()).collect();
                    let expected = match ODD.contains(&k) {
                        true => class,
                        false => &["seg-ans"],
                    };
                    assert_eq!(classes, expected, "day {k} at {width} px");
                }
            }
        }
    }
}

// Property: the strips of four relays over 30 days leave the page of a comparison 25 KB, where every day has every outcome
// and is not like the one before, with both medians and onion addresses; its other blocks are 20 KB in the design, with
// three relays (design/study/product/relays-compare.html). The largest strips that there can be leave it 13 KB: no two
// days share a hatch, with unknown rounds or with any round on every second day only. Source of truth: the budget of
// 100 KB of docs/spec/web.md#speed, and two to four relays of docs/spec/web.md#compare.
#[test]
fn health_strips_fit_a_page() {
    let first = 20_785;
    let names: Vec<String> = (first..first + 30).map(fmt::day).collect();
    let days = |unknown: u32, step: usize| -> Vec<Day<'_>> {
        let days = names.iter().zip(0..).step_by(step);
        days.map(|(name, k): (_, u32)| {
            let unknown = if k % unknown == 0 { 117 + k % 4 } else { 0 };
            let counts = [1_240 - k, 112 + k % 7, 110 + k % 5, 109 + k % 11, unknown];
            day(name, counts, Some((1_080 + u64::from(k), 11_130)))
        })
        .collect()
    };
    for (what, days, most) in [
        ("every day", days(1, 1), 75_000),
        ("unknown every second day", days(2, 1), 87_000),
        ("rounds every second day", days(1, 2), 87_000),
    ] {
        for count in 1..=4 {
            let relay = Health {
                relay: ONION,
                days: days.clone(),
            };
            // the page of one relay has one form of it, with its values under a pointer
            let of = Frame {
                is_narrow: count == 1,
                ..frame("h")
            };
            let html = health_strip(&of, first, 30, &vec![relay; count]);
            let html = html.as_str();
            let drawings = html.find("<div class=\"chart-nums\"").unwrap();
            let size = format!("{what}, {count}: {} bytes, {drawings} drawn", html.len());
            assert!(html.len() < most && drawings < 35_000, "{size}");
            assert_eq!(table(&tags(html)).len(), 30 * count);
        }
    }
}

/// The rows of a ranked list: each cell as its text.
fn list(html: &str) -> Vec<Vec<String>> {
    let found = tags(html);
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tag in found
        .iter()
        .skip_while(|t| t.name != "tbody")
        .take_while(|t| t.name != "/tbody")
    {
        match tag.name.as_str() {
            "tr" => rows.push(Vec::new()),
            "td" => rows.last_mut().unwrap().push(tag.text.clone()),
            "span" | "a" | "/a" | "/span" | "svg" | "/svg" => rows
                .last_mut()
                .unwrap()
                .last_mut()
                .unwrap()
                .push_str(&tag.text),
            _ => {}
        }
    }
    rows
}

// Property: a ranking of 25 shows 20 rows and one row "5 more families", whose shares add up to the whole; a row says how many
// places it moved, and a new one says so. Source of truth: the row "a ranking" of docs/spec/web.md#charts, and the sums
// of the fixture: 25 values from 2,500 down by 100, together 32,500.
#[test]
fn ranked_list() {
    let names: Vec<String> = (1..=25).map(|i| format!("family {i}")).collect();
    let rows: Vec<Rank<'_>> = names
        .iter()
        .zip(1..)
        .map(|(name, i)| Rank {
            name,
            link: (i == 1).then_some("/kinds"),
            counted: (i == 1).then_some("/events"),
            value: 2_600 - 100 * i,
            before: match i {
                2 => Some(3),
                3 => Some(5),
                4 => None,
                5 => Some(2),
                i => Some(i),
            },
        })
        .collect();
    let ranking = Ranking {
        things: "Family",
        unit: "Events",
        whole: Whole::Parts(["family", "families"]),
        rows: 20,
        compared: Compared::Position("2026-10"),
    };
    let html = ranked(&frame("r"), &ranking, &rows);
    let found = list(&html);
    assert_eq!(found.len(), 21);
    assert_eq!(found[0], ["1 family 1", "2,500", "7.7\u{a0}%", "", "same"]);
    let moved: Vec<&str> = found.iter().take(6).map(|row| row[4].as_str()).collect();
    assert_eq!(moved, ["same", "+1", "+2", "new", "−3", "same"]);
    // the last five: 500 + 400 + 300 + 200 + 100
    assert_eq!(
        found[20],
        [" 5 more families", "1,500", "4.6\u{a0}%", "", ""]
    );
    let events: f64 = found.iter().map(|row| number(&row[1])).sum();
    let shares: f64 = found.iter().map(|row| number(&row[2])).sum();
    assert!(
        near(events, 32_500.0, 0.5) && near(shares, 100.0, 21.0 * 0.05),
        "{shares}"
    );
    // the bar of each row is its share, on a ground of 100 %
    let found = tags(html.as_str());
    let bars: Vec<f64> = found
        .iter()
        .filter(|t| t.is("bar"))
        .map(|t| along(t, "width", 1.0))
        .collect();
    assert_eq!(bars.len(), 21);
    let share = |value: f64| value / 32_500.0;
    assert!(near(bars[0], share(2_500.0), 1e-4) && near(bars[20], share(1_500.0), 1e-4));
    let grounds = found.iter().filter(|t| t.is("track-r"));
    assert!(grounds.map(|t| t.get("width")).all(|w| w == Some("100%")));
    assert!(
        found
            .iter()
            .any(|t| t.name == "a" && t.get("href") == Some("/kinds"))
    );
    let counted = found.iter().find(|t| t.get("href") == Some("/events"));
    assert_eq!(counted.unwrap().text, "2,500");

    // the same column with the change of the value
    let changed = Ranking {
        compared: Compared::Value("2026-10"),
        ..ranking
    };
    let row = Rank {
        value: 58_240_000,
        before: Some(56_000_000),
        ..rows[0]
    };
    let changed = list(&ranked(&frame("r"), &changed, &[row, rows[3]]));
    assert!(
        changed[0][4].contains("4.0\u{a0}% on 2026-10"),
        "{changed:?}"
    );
    assert_eq!(changed[1][4], "new");

    // rows that overlap leave nothing to state, and with no period before there is no column of it
    let ranking = Ranking {
        whole: Whole::Overlap(5_000),
        compared: Compared::Nothing,
        rows: 500,
        ..ranking
    };
    let found = list(&ranked(&frame("r"), &ranking, &rows));
    assert_eq!((found.len(), found[0].len()), (20, 4));
    assert_eq!(found[0][2], "50.0\u{a0}%");
    // one row of nothing, one that is all, and lists of one row with more of them behind it
    for (values, share, last) in [
        (vec![0], "0\u{a0}%", None),
        (vec![4], "100.0\u{a0}%", None),
        (vec![4, 4], "50.0\u{a0}%", Some([" 1 more family", "4"])),
        (vec![4, 0], "100.0\u{a0}%", Some([" 1 more family", "0"])),
        // the rows that are not shown can be more than the first one
        (
            vec![4, 6, 6],
            "25.0\u{a0}%",
            Some([" 2 more families", "12"]),
        ),
    ] {
        let ranking = Ranking {
            whole: Whole::Parts(["family", "families"]),
            rows: 1,
            ..ranking
        };
        let of = |value: &u64| Rank {
            value: *value,
            ..rows[0]
        };
        let all: Vec<Rank<'_>> = values.iter().map(of).collect();
        let html = ranked(&frame("r"), &ranking, &all);
        let found = list(&html);
        assert_eq!(found[0][2], share);
        let after = found.get(1).map(|row| [row[0].as_str(), row[1].as_str()]);
        assert_eq!(after, last);
        assert!(found.len() <= 2, "{found:?}");
        let found = tags(html.as_str());
        let mut bars = found.iter().filter(|t| t.is("bar"));
        assert!(
            bars.all(|bar| along(bar, "width", 1.0) <= 1.0),
            "{values:?}"
        );
    }
    let none = ranked(&frame("r"), &ranking, &[]);
    assert!(none.as_str().contains("Nothing to draw."));
}

/// A cover of `most` relays whose share goes through `knots` and between them with the logarithm of the rank.
fn cover(most: u32, knots: &[(f64, f64)]) -> Vec<(u64, f64)> {
    (1..=most)
        .map(|rank| {
            let at = f64::from(rank);
            let pair = knots.windows(2).find(|pair| at <= pair[1].0).unwrap();
            let ((r0, s0), (r1, s1)) = (pair[0], pair[1]);
            let share = s0 + (s1 - s0) * (at / r0).ln() / (r1 / r0).ln();
            (u64::from(rank), share)
        })
        .collect()
}

fn curve(points: &[(u64, f64)]) -> String {
    let cover = Cover {
        things: "relays",
        whole: "events of 2027-05",
        curves: &[Curve {
            name: "all events",
            points,
        }],
    };
    cumulative(&frame("c"), &cover)
}

/// The dots of the first SVG of a form: the words of each under a pointer, and its place in a box `width` pixels wide. The
/// drawing of the design has them in a title.
fn marked(tags: &[Tag], form: &str) -> Vec<(String, f64, f64)> {
    let form = of_form(tags, form);
    let mut words = under_a_pointer(form).into_iter();
    let dots = form.iter().enumerate().filter(|(i, t)| {
        let mut within = form[i + 1..].iter();
        let next = within.find(|t| !["title", "/title"].contains(&t.name.as_str()));
        t.name == "svg" && next.is_some_and(|t| t.name == "circle")
    });
    dots.map(|(i, dot)| {
        let words = words.next().unwrap_or_else(|| form[i + 1].text.clone());
        (words, along(dot, "x", 1.0), dot.px("y"))
    })
    .collect()
}

// Property: the curve has its marks at the first rank that holds 50 %, 90 % and 99 %, each with its label, on a log axis
// that says so, from the first relay to 100 % at the last. Source of truth: the fixture, whose shares go through these
// ranks, and the logarithm of a rank.
#[test]
fn cumulative_marks() {
    let points = cover(
        1_482,
        &[
            (1.0, 0.19),
            (5.0, 0.5),
            (41.0, 0.9),
            (612.0, 0.99),
            (1_482.0, 1.0),
        ],
    );
    let found = tags(curve(&points).as_str());
    assert!(words(&found).contains("relays, the largest first · log scale"));
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let dots = marked(&found, form);
        let [high, low] = [100.0, 0.0].map(|percent| {
            let labels = labels(&found, form);
            labels
                .iter()
                .find(|(v, _)| near(*v, percent, 0.1))
                .unwrap()
                .1
                - 4.0
        });
        assert_eq!(dots.len(), 3);
        for ((title, x, y), (rank, percent)) in
            dots.iter().zip([(5.0, 50.0), (41.0, 90.0), (612.0, 99.0)])
        {
            assert_eq!(*title, format!("{rank} relays · {percent} %"));
            assert!(
                near(*x, f64::ln(rank) / f64::ln(1_482.0), 1e-5),
                "{title}: {x}"
            );
            assert!(
                near(*y, low + (high - low) * percent / 100.0, 1.0),
                "{title}: {y}"
            );
            let texts = texts(&found, form, width);
            let (long, short) = (title.clone(), format!("{rank} · {percent} %"));
            assert!(
                texts
                    .iter()
                    .any(|(.., text)| *text == long || *text == short),
                "{form}: {texts:?}"
            );
        }
        let line = marks(&found, form, width);
        let line = &line
            .iter()
            .find(|m| m.class.starts_with("line"))
            .unwrap()
            .at;
        let (first, last) = (line[0], line[line.len() - 1]);
        assert!(
            near(first.1, low, 1.0) && near(last.1, high, 1.0),
            "{first:?} {last:?}"
        );
        // a step has no slope
        assert!(
            line.windows(2)
                .all(|p| p[0].0 == p[1].0 || p[0].1 == p[1].1)
        );
    }
    let rows = table(&found);
    assert_eq!(rows[rows.len() - 1], ["1,482", "100.0\u{a0}%", ""]);
    let noted: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| !r[2].is_empty())
        .map(|r| (r[0].as_str(), r[2].as_str()))
        .collect();
    assert_eq!(noted, [("5", "50 %"), ("41", "90 %"), ("612", "99 %")]);
}

// Property: one relay is one mark, relays of one size are a straight rise, a sum that misses its share by the last digit
// has its mark, two curves have one axis and their names, and 100,000 relays give a drawing that stays small. Source of
// truth: 10 relays with 0.1 each, whose sum in floating point is 0.99…, and the largest rank of the two curves.
#[test]
fn cumulative_of_odd_covers() {
    let found = tags(curve(&[(1, 1.0)]).as_str());
    let dots = marked(&found, "chart-w");
    assert_eq!(
        (dots.len(), dots[0].0.as_str(), dots[0].1),
        (1, "1 · 99 %", 0.0)
    );
    assert_eq!(table(&found), [["1", "100.0\u{a0}%", "99 %"]]);

    let mut sum = 0.0;
    let equal: Vec<(u64, f64)> = (1..=10)
        .map(|rank| {
            sum += 0.1;
            (rank, sum)
        })
        .collect();
    let titles: Vec<String> = marked(&tags(curve(&equal).as_str()), "chart-w")
        .into_iter()
        .map(|d| d.0)
        .collect();
    assert_eq!(
        titles,
        ["5 relays · 50 %", "9 relays · 90 %", "10 relays · 99 %"]
    );

    let many = cover(100_000, &[(1.0, 0.0001), (100_000.0, 1.0)]);
    let html = curve(&many);
    let rows = table(&tags(html.as_str()));
    assert!(
        rows.len() < 130 && html.as_str().len() < 40_000,
        "{} rows",
        rows.len()
    );
    assert_eq!(rows[rows.len() - 1][0], "100,000");

    // the points of the second curve end before the axis
    let two = [
        Curve {
            name: "all events",
            points: &equal,
        },
        Curve {
            name: "notes",
            points: &[(1, 0.6), (2, 0.95), (4, 1.0)],
        },
    ];
    let cover = Cover {
        things: "relays",
        whole: "events of 2027-05",
        curves: &two,
    };
    let found = tags(cumulative(&frame("c"), &cover).as_str());
    let titles: Vec<String> = marked(&found, "chart-w").into_iter().map(|d| d.0).collect();
    assert_eq!(
        titles[3..],
        [
            "notes · 1 · 50 %",
            "notes · 2 relays · 90 %",
            "notes · 4 relays · 99 %"
        ]
    );
    let drawn = marks(&found, "chart-w", 720.0);
    let drawn: Vec<&str> = drawn
        .iter()
        .filter_map(|m| m.class.strip_prefix("line "))
        .collect();
    assert_eq!(drawn, ["cp-1", "cp-2"]);
    assert_eq!(
        key(&found),
        pairs_of(&[("band cp-1", "all events"), ("band cp-2", "notes")])
    );
    let rows = table(&found);
    assert_eq!(rows[1], ["2", "20.0\u{a0}%", "95.0\u{a0}%", "notes 90 %"]);
    assert_eq!(
        rows[9],
        ["10", "100.0\u{a0}%", "100.0\u{a0}%", "all events 99 %"]
    );

    for points in [&[][..], &[(0, 0.5)], &[(1, f64::NAN)]] {
        assert!(
            curve(points).as_str().contains("Nothing to draw."),
            "{points:?}"
        );
    }
}

fn months() -> Plot<'static> {
    Plot {
        x: Axis::Months {
            year: 2027,
            month: 1,
        },
        period: "Month",
        unit: "events",
    }
}

/// The small charts of a figure: the text over each, and its SVG.
fn small_charts(tags: &[Tag]) -> Vec<(String, &[Tag])> {
    let starts = tags.iter().enumerate().filter(|(_, t)| t.is("mult"));
    starts
        .map(|(from, _)| {
            let end = from + tags[from..].iter().position(|t| t.name == "/div").unwrap();
            let chart = &tags[from..end];
            let svg = svgs(chart)[0];
            let at = chart.iter().position(|t| t.name == "svg").unwrap();
            (words(&chart[..at]), svg)
        })
        .collect()
}

// Property: six series are six small charts whose columns stand at the same places, one for each period, and each has a
// scale of its own: its largest column fills it and its words say that value. Source of truth: the row "events by
// family over time" of docs/spec/web.md#charts and the largest value of each series of the fixture.
#[test]
fn multiples_share_x() {
    let given: Vec<Vec<f64>> = (0..6)
        .map(|i| [3.0, 4.0, 1.0, 2.0].map(|v| v * 10_f64.powi(i)).into())
        .collect();
    let names = ["Reactions", "Notes", "Lists", "Wraps", "Reposts", "Zaps"];
    let series: Vec<Series<'_>> = names
        .iter()
        .zip(&given)
        .map(|(name, v)| one(name, whole(v)))
        .collect();
    let found = tags(multiples(&frame("m"), &months(), &series).as_str());
    let charts = small_charts(&found);
    assert_eq!(charts.len(), 6);
    let mut first: Option<Vec<(f64, f64)>> = None;
    for (((over, svg), values), name) in charts.iter().zip(&given).zip(names) {
        let count = |v: f64| fmt::count(format!("{v}").parse().unwrap());
        let [last, largest] = [values[3], values[1]].map(count);
        assert_eq!(*over, format!("{name} {last}largest {largest}, Feb 2027"));
        assert!(words(svg).contains("Jan 2027Apr 2027"));
        let bars = said(svg, 240.0);
        let across: Vec<(f64, f64)> = bars.iter().map(|b| (b.at[0].0, b.at[1].0)).collect();
        assert_eq!(first.get_or_insert_with(|| across.clone()), &across);
        let floor = bars[0].at[1].1;
        for (bar, v) in bars.iter().zip(values) {
            assert!(
                near(floor - bar.at[0].1, 46.0 * v / values[1], 0.02),
                "{name}: {bar:?}"
            );
        }
    }
    let rows = table(&found);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[1],
        ["2027-02", "4", "40", "400", "4,000", "40,000", "400,000"]
    );

    let buckets = Plot {
        x: Axis::Buckets {
            names: ["< 1 s", "1 s", "10 s", "1 min"].map(str::to_owned).into(),
            log: true,
            marks: Vec::new(),
        },
        period: "Delay",
        ..months()
    };
    let found = tags(multiples(&frame("m"), &buckets, &series).as_str());
    let shown = found.iter().take_while(|t| !t.is("chart-nums"));
    let shown: String = shown.map(|t| t.text.as_str()).collect();
    assert!(shown.contains("Delay\u{a0}· log scale"), "{shown}");
}

/// A share by month, in percent.
fn shares() -> Plot<'static> {
    Plot {
        unit: "% on one relay",
        ..months()
    }
}

// Property: the axis of a share ends at 100, whatever its values are, so 50 % is half of the plot in every chart; the axis
// of a count ends over its largest value. Source of truth: the rules of docs/spec/web.md#charts; the values by hand.
#[test]
fn a_share_ends_at_100() {
    for values in [[20.5, 50.0, 100.0], [0.2, 50.0, 0.4]] {
        let line = [one("notes", whole(&values)), one("events", whole(&values))];
        let bars = columns(&frame("c"), &shares(), &whole(&values));
        for html in [bars, series(&frame("l"), &shares(), &line)] {
            let found = tags(html.as_str());
            for form in ["chart-w", "chart-n"] {
                let labels = labels(&found, form);
                let last = labels[labels.len() - 1];
                assert!(near(labels[0].0, 0.0, 1e-9) && near(last.0, 100.0, 1e-9));
            }
        }
        let found = tags(columns(&frame("c"), &shares(), &whole(&values)).as_str());
        let bars = marks(&found, "chart-w", 720.0);
        let half = bars.iter().filter(|m| m.class == "bar").nth(1).unwrap();
        assert!(near(half.at[1].1 - half.at[0].1, 75.0, 0.6), "{half:?}");
    }
    let count = tags(columns(&frame("c"), &months(), &whole(&[20.5, 50.0])).as_str());
    assert!(labels(&count, "chart-w").iter().all(|(v, _)| *v < 99.0));
}

// Property: a column is 48 px wide at most, in every box, and those of many periods take the room that there is. Source of
// truth: the rules of docs/spec/web.md#charts.
#[test]
fn a_column_is_no_block() {
    let widest = |html: &str, form: &str, width: f64| {
        let marks = marks(&tags(html), form, width);
        let bars = marks.iter().filter(|m| m.class.starts_with("ba"));
        let wide = bars.map(|m| m.at[m.at.len() - 1].0 - m.at[0].0);
        wide.map(f64::abs).fold(0.0, f64::max)
    };
    for n in [2, 3, 7, 12, 30] {
        let values = whole(&vec![5.0; n]);
        let lone = columns(&frame("c"), &months(), &values);
        let parts = [one("a", values.clone()), one("b", values.clone())];
        let parts = stacked(&frame("s"), &months(), &parts);
        for (form, width) in [("chart-w", 1_200.0), ("chart-n", 236.0), ("chart-n", 719.0)] {
            for html in [&lone, &parts] {
                let wide = widest(html.as_str(), form, width);
                assert!(wide > 2.0 && wide < 49.0, "{n}, {form}, {width}: {wide}");
            }
        }
    }
    let many = columns(&frame("c"), &months(), &whole(&[5.0; 30]));
    assert!(widest(many.as_str(), "chart-w", 1_200.0) > 18.0);
}

// Property: 100 periods are columns, and one more makes a line of the same values. Source of truth: docs/spec/web.md#charts.
#[test]
fn many_periods_are_a_line() {
    let of = |n: usize| {
        let values: Vec<f64> = (0..n)
            .map(|k| if k == 40 { 900.0 } else { 300.0 })
            .collect();
        let html = columns(&frame("c"), &days(20_000), &whole(&values));
        let found = tags(html.as_str());
        let has = |class: &str| found.iter().any(|t| t.is(class));
        (has("bar"), has("line"), table(&found).len())
    };
    assert_eq!((of(100), of(101)), ((true, false, 100), (false, true, 101)));
}

// Property: a number of another period is a mark over the column that stands against it, at its height on the same axis,
// which holds it too; a period with no such number has no mark; the key names it and the words under the pointer have it.
// Source of truth: the values of the fixture and the labels of the axis.
#[test]
fn another_period_is_a_mark() {
    let then = [Some(80.0), None, Some(20.0)];
    let against = |series: usize| Then {
        name: "a year before",
        values: vec![then.to_vec(); series],
    };
    let now = whole(&[40.0, 60.0, 50.0]);
    let lone = chart::columns_against(&frame("c"), &months(), &now, Some(&against(1)));
    let found = tags(lone.figure.as_str());
    assert_eq!(key(&found), pairs_of(&[("then", "a year before")]));
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let labels = labels(&found, form);
        let (floor, last) = (labels[0], labels[labels.len() - 1]);
        let unit = (floor.1 - last.1) / last.0;
        let marks = marks(&found, form, width);
        let bars: Vec<&Mark> = marks.iter().filter(|m| m.class == "bar").collect();
        let marks: Vec<&Mark> = marks.iter().filter(|m| m.class == "then").collect();
        let wanted = [(bars[0], 80.0), (bars[2], 20.0)];
        assert_eq!(marks.len(), wanted.len());
        for (mark, (bar, value)) in marks.iter().zip(wanted) {
            let ends = |m: &Mark, of: fn(&(f64, f64)) -> f64| {
                let of = m.at.iter().map(of);
                of.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)))
            };
            let (top, under) = ends(mark, |p| p.1);
            let bottom = ends(bar, |p| p.1).1;
            assert!(
                near(bottom - f64::midpoint(top, under), value * unit, 0.6),
                "{mark:?}"
            );
            let (left, right) = ends(mark, |p| p.0);
            let (from, to) = ends(bar, |p| p.0);
            assert!(left < from && right > to, "{mark:?} over {bar:?}");
        }
    }
    let words = words(&found);
    assert!(
        words.contains("a year before") && words.contains("80"),
        "{words}"
    );
    let two = [one("kind 1", now.clone()), one("kind 7", now)];
    let two = chart::multiples_against(&frame("m"), &months(), &two, Some(&against(2)));
    let found = tags(two.figure.as_str());
    assert_eq!(key(&found), pairs_of(&[("then", "a year before")]));
    for (_, svg) in small_charts(&found) {
        let marks = marks(svg, "", 240.0);
        assert_eq!(marks.iter().filter(|m| m.class == "then").count(), 2);
    }
}

// Property: on a phone each line has its name at the line, where it covers no line; on a wide box the way from the last
// point of a line to its label is drawn where a period stands between them. Source of truth: docs/spec/web.md#charts, "a
// colour never works alone".
#[test]
fn a_line_has_its_name() {
    let far = [
        one("signed an event", whole(&[32.0, 34.0, 36.0, 38.0, 40.0])),
        one(
            "on two days or more",
            [
                whole(&[12.0, 13.0, 14.0, 15.0]),
                vec![Value::None("not yet")],
            ]
            .concat(),
        ),
    ];
    let found = tags(series(&frame("l"), &months(), &far).as_str());
    let named = texts(&at_rest(found.clone()), "chart-n", 236.0);
    for name in ["signed an event", "on two days or more"] {
        assert!(
            named.iter().any(|(.., text)| text == name),
            "{name}: {named:?}"
        );
    }
    let marks = marks(&found, "chart-w", 720.0);
    let way: Vec<&Mark> = marks.iter().filter(|m| m.class == "lead-r").collect();
    let line = marks.iter().find(|m| m.class == "line cp-2").unwrap();
    let last = line.at.last().unwrap().0;
    assert!(
        way.len() == 1 && near(way[0].at[0].0, last, 0.6),
        "{way:?} {line:?}"
    );
    // two lines on one place have no room for two names
    let near_lines = [
        one("first", whole(&[30.0, 31.0, 30.0])),
        one("second", whole(&[31.0, 30.0, 31.0])),
    ];
    let found = tags(series(&frame("l"), &months(), &near_lines).as_str());
    assert_eq!(key(&found).len(), 2);
}

// Property: each number of relays has a row with a full mark at the time of half of its events and a ring at that of 95 %,
// on one log axis from the first arrival, whose end has both; the two times stand in the row, and the numbers have them
// with the events. Source of truth: the times of the fixture; the axis `log10(1 + ms)` by hand.
#[test]
fn spread_has_two_marks() {
    let row = |name: &str, events, within: [u64; 3]| Spread {
        name: name.to_owned(),
        events,
        within: within.map(|ms| (ms, Html::text(&format!("under {ms} ms")))),
    };
    let rows = [
        row("2 relays", 900, [16, 64, 128]),
        row("3 to 4 relays", 500, [512, 8_192, 65_536]),
        row("50 or more relays", 1, [4_096, 4_096, 4_096]),
    ];
    let html = chart::spread(&frame("s"), AXIS, &rows);
    let found = tags(html.figure.as_str());
    assert_eq!(
        key(&found),
        pairs_of(&[("mk", "half of the events"), ("band-out", "95 % of them")])
    );
    let at = |ms: f64| (1.0 + ms).log10() / 10_001_f64.log10();
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let svg = &svgs(of_form(&found, form))[0][0];
        let plot = width - f64::from(svg.padding("pl-") + svg.padding("pr-"));
        let marks = marks(&found, form, width);
        let of = |class: &str| -> Vec<f64> {
            let marks = marks.iter().filter(|m| m.class == class);
            marks.map(|m| m.at[0].0 / plot).collect()
        };
        for (class, times) in [
            ("mk", [16.0, 512.0, 4_096.0]),
            ("band-out", [64.0, 8_192.0, 4_096.0]),
        ] {
            let found = of(class);
            assert_eq!(found.len(), 3, "{class}");
            for (found, ms) in found.into_iter().zip(times) {
                assert!(near(found, at(ms), 0.002), "{class}, {ms}: {found}");
            }
        }
        let said = texts(&found, form, width);
        for wanted in ["3 to 4 relays", "half 512 ms, 95 % ≈8 s"] {
            assert!(said.iter().any(|(.., text)| text == wanted), "{said:?}");
        }
    }
    let rows = table(&tags(html.numbers.as_str()));
    assert_eq!(
        rows[0],
        [
            "2 relays",
            "900",
            "under 16 ms",
            "under 64 ms",
            "under 128 ms"
        ]
    );
    assert!(
        chart::spread(&frame("s"), AXIS, &[])
            .figure
            .as_str()
            .contains("the document counts nothing")
    );
}

// Property: in the table of a chart the words that every cell of a column has stand once, above the table with the name of
// the column, and its cells have a dash; where another column of that name has a number, each cell keeps its words. Source of
// truth: docs/spec/web.md#said-once.
#[test]
fn words_of_every_row_stand_once() {
    let two = [
        one("kind 1", whole(&[3.0, 4.0])),
        one("kind 7", vec![Value::None("not asked again yet"); 2]),
    ];
    let table_of = |of: [&str; 2]| {
        let heads = ["change".to_owned()];
        let kinds = [["not comparable"; 2], of];
        let cells = kinds.map(|kind| kind.map(|cell| vec![cell.to_owned()]).to_vec());
        let html = chart::numbers_beside(&frame("n"), &months(), &two, (&heads, &cells));
        tags(html.as_str())
    };
    let found = table_of(["", "not comparable"]);
    assert!(words(&found).contains("change: not comparable"));
    assert!(words(&found).contains("kind 7: not asked again yet"));
    let [first, second] = &table(&found)[..] else {
        panic!("two rows");
    };
    assert_eq!(first[1..], ["3", "–", "–", ""]);
    assert_eq!(second[1..], ["4", "–", "–", "–"]);
    // the change of the kind 7 is known
    let found = table_of(["", "+2 %"]);
    assert_eq!(table(&found)[1][1..], ["4", "not comparable", "–", "+2 %"]);
}

// Property: a small chart has a column for each period while a period is 4 px wide in its smallest box, of 200 px; with one
// period more it is a line through every whole value, under it one band for the months of low coverage side by side, the
// other period as a line in the colour of its marks, and the value of the running month a ring. Source of truth: 200 / 4,
// and the values.
#[test]
fn small_charts_of_many_periods_are_lines() {
    let of = |n: u32| {
        let value = |k: u32| match k {
            10..=19 => Value::Low(f64::from(k + 1)),
            k if k + 1 == n => Value::so_far(5.0),
            k => Value::Whole(f64::from(k + 1)),
        };
        let values: Vec<Value> = (0..n).map(value).collect();
        let then = Then {
            name: "a year before",
            values: vec![(0..n).map(|k| Some(f64::from(n - k))).collect(); 2],
        };
        let two = [one("kind 1", values.clone()), one("kind 7", values)];
        let two = chart::multiples_against(&frame("m"), &months(), &two, Some(&then));
        tags(two.figure.as_str())
    };
    let found = of(50);
    for (_, svg) in small_charts(&found) {
        let marks = marks(svg, "", 200.0);
        let count = |class: &str| marks.iter().filter(|m| m.class == class).count();
        // 39 whole ones, 10 of low coverage and the outline of the running month
        assert_eq!((count("bar"), count("then")), (39, 50));
        assert_eq!((count("hatchbox lowbar"), count("bar-part")), (10, 1));
        assert!(!svg.iter().any(|t| t.is("line")));
    }
    let found = of(51);
    assert_eq!(
        key(&found),
        pairs_of(&[("then", "a year before"), ("hatchbox", "low coverage")])
    );
    for (_, svg) in small_charts(&found) {
        let marks = marks(svg, "", 200.0);
        let of =
            |class: &str| -> Vec<&Mark> { marks.iter().filter(|m| m.class == class).collect() };
        assert!(of("bar").is_empty() && of("then").is_empty());
        let (own, then) = (of("line c-ink"), of("line cp-2"));
        assert_eq!((own.len(), then.len()), (1, 1));
        assert_eq!((own[0].at.len(), then[0].at.len()), (50, 51));
        // where both have one value the own line is seen
        let place = |of: &str| marks.iter().position(|m| m.class == of);
        assert!(place("line c-ink") > place("line cp-2"));
        // the own line rises to 50 of 51, the other one falls from 51
        assert!(own[0].at[0].1 > own[0].at[49].1 && then[0].at[0].1 < then[0].at[50].1);
        let low = of("hatchbox lowband");
        assert_eq!(low.len(), 1);
        let (from, to) = (low[0].at[0].0, low[0].at[1].0);
        assert!(near(from, 200.0 * 10.0 / 51.0, 0.1) && near(to, 200.0 * 20.0 / 51.0, 0.1));
        assert_eq!(svg.iter().filter(|t| t.name == "circle").count(), 1);
    }
}

// Property: with 80 series each has its chart, its column in the table and a hatch of its own; a series with no value,
// with zeros only or shorter than the others is no chart of another shape. Source of truth: the count of the series, and
// "unknown is not zero" (docs/spec/web.md#states).
#[test]
fn multiples_of_many() {
    let names: Vec<String> = (0..80).map(|i| format!("kind {i}")).collect();
    let mut series: Vec<Series<'_>> = names
        .iter()
        .map(|n| one(n, whole(&[1.0, 2.0, 3.0])))
        .collect();
    series[0].values = whole(&[0.0; 3]);
    series[1].values = vec![Value::None("not recorded"); 3];
    series[2].values = whole(&[7.0]);
    series[3].values[1] = Value::Low(9.0);
    let found = tags(multiples(&frame("m"), &months(), &series).as_str());
    let charts = small_charts(&found);
    assert_eq!((charts.len(), table(&found)[0].len()), (80, 82));
    let zeros = marks(charts[0].1, "", 240.0);
    assert!(
        zeros.len() == 3 && zeros.iter().all(|m| near(m.at[0].1, m.at[1].1, 0.01)),
        "{zeros:?}"
    );
    assert!(charts[0].0.contains("largest 0,"));
    assert!(marks(charts[1].1, "", 240.0).is_empty());
    // why it is empty stands beside its name, and its place has the ends of the time alone
    assert_eq!(charts[1].0.trim(), "kind 1 not recorded");
    assert_eq!(words(charts[1].1), "Jan 2027Mar 2027");
    let short = marks(charts[2].1, "", 240.0);
    assert!(short.len() == 1 && short[0].class == "bar", "{short:?}");
    assert!(charts[2].0.contains("no value"));
    assert!(charts[3].0.contains("largest 9, low coverage, Feb 2027"));
    assert!(
        marks(charts[3].1, "", 240.0)
            .iter()
            .any(|m| m.class == "hatchbox lowbar")
    );
    let key: Vec<&str> = found
        .iter()
        .filter(|t| t.name == "/svg" && !t.text.is_empty())
        .map(|t| t.text.as_str())
        .collect();
    assert_eq!(key[..1], ["low coverage"]);
    // the words of the empty places stand in them
    assert!(words(charts[2].1).contains("no value"));
    assert!(
        multiples(&frame("m"), &months(), &[])
            .as_str()
            .contains("No period to draw.")
    );
}

// Property: in each column the heights of the parts add up to the height of their whole on the axis, each part as high as
// its value, and the table has a column for each part and one for all. Source of truth: the sums of the fixture and the
// labels of the axis.
#[test]
fn stacked_parts_add_up() {
    let names = [
        "retention",
        "superseded",
        "deleted",
        "expired",
        "other",
        "no cause",
    ];
    let given = [
        [41_200.0, 43_900.0, 0.0, 47_800.0],
        [28_400.0, 29_100.0, 0.0, 31_200.0],
        [9_100.0, 9_400.0, 0.0, 10_300.0],
        [2_100.0, 2_300.0, 0.0, 2_600.0],
        [800.0, 760.0, 0.0, 1.0],
        [3_900.0, 3_700.0, 7.0, 3_800.0],
    ];
    let parts: Vec<Series<'_>> = names
        .iter()
        .zip(given)
        .map(|(name, v)| one(name, whole(&v)))
        .collect();
    let found = tags(stacked(&frame("s"), &months(), &parts).as_str());
    let colours = (1..).map(|i| format!("band cp-{i}"));
    let words: Vec<(String, String)> = colours.zip(names.map(str::to_owned)).collect();
    assert_eq!(key(&found), words);
    let rows = table(&found);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let labels = labels(&found, form);
        let (floor, last) = (labels[0].1, labels[labels.len() - 1]);
        // the labels say thousands
        let unit = (floor - last.1) / (last.0 * 1_000.0);
        let marks = marks(&found, form, width);
        for (k, row) in rows.iter().enumerate() {
            let column: Vec<&Mark> = marks
                .iter()
                .filter(|m| m.title.starts_with(&said_day(&row[0])))
                .collect();
            let high = |m: &Mark| m.at[1].1 - m.at[0].1;
            let whole: f64 = given.iter().map(|part| part[k]).sum();
            assert_eq!(number(&row[7]), whole);
            let drawn: f64 = column.iter().map(|m| high(m)).sum();
            assert!(near(drawn, whole * unit, 1.0), "{form} {row:?}: {drawn}");
            for (i, (name, part)) in names.iter().zip(given).enumerate() {
                assert_eq!(number(&row[i + 1]), part[k]);
                let mark = column
                    .iter()
                    .find(|m| m.class == format!("band cp-{}", i + 1));
                assert_eq!(mark.is_some(), part[k] > 0.0, "{form} {row:?} {name}");
                let Some(mark) = mark else { continue };
                // the least of a part, and a path has its places in ten thousandths of the plot
                assert!(near(high(mark), part[k] * unit, 1.01), "{form} {mark:?}");
                assert!(high(mark) >= 0.99);
                for (name, value) in [(*name, &row[i + 1]), ("All", &row[7])] {
                    assert!(
                        mark.title.contains(&format!(" · {name} · {value}")),
                        "{mark:?}"
                    );
                }
            }
        }
    }
}

// Property: the months of the coverage have the looks that the bands of the same page have for the same words: what a relay
// covered, covered in part or refused has the look of such a time, and what nobody asked for is the hatch, as high as its
// number; the key names each, and nothing there is low coverage. Source of truth: the key of the bands, the rule of
// docs/spec/web.md#coverage, and the numbers written here.
#[test]
fn months_look_like_the_bands() {
    let names = ["covered", "partly", "refused", "paused", "not asked"];
    let given = [
        [50.0, 60.0],
        [20.0, 10.0],
        [10.0, 5.0],
        [5.0, 5.0],
        [15.0, 20.0],
    ];
    let parts: Vec<Series<'_>> = names
        .iter()
        .zip(given)
        .map(|(name, v)| one(name, whole(&v)))
        .collect();
    let plot = Plot {
        unit: "relays",
        ..months()
    };
    let drawn = chart::stacked(&frame("m"), &plot, &parts, Looks::Coverage);
    let found = tags(drawn.figure.as_str());
    let looks: HashMap<String, String> = key(&found)
        .into_iter()
        .map(|(look, name)| (name, look))
        .collect();
    assert_eq!(looks.len(), names.len(), "{looks:?}");
    assert!(
        names.iter().all(|name| looks.contains_key(*name)),
        "{looks:?}"
    );
    let bands = tags(year_of_bands().as_str());
    let of_band = |words: &str| {
        let mut parts = bands.split(|t| t.is("kp"));
        let is_it = |part: &&[Tag]| part.iter().any(|t| t.name == "/svg" && t.text == words);
        let boxes = parts.find(is_it).unwrap().iter();
        let boxes = boxes
            .take_while(|t| t.name != "/svg")
            .filter(|t| t.name == "rect");
        boxes.filter_map(|t| t.get("class")).collect::<Vec<&str>>()
    };
    for (name, words) in [
        ("covered", "covered"),
        ("partly", "covered up to a point"),
        ("refused", "covers nothing"),
        ("not asked", NEVER),
    ] {
        assert!(of_band(words).contains(&looks[name].as_str()), "{name}");
    }
    let each: BTreeSet<&String> = looks.values().collect();
    assert_eq!(each.len(), names.len(), "two parts look the same");
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let high = |class: &str, k: usize| {
            let mark = marks.iter().filter(|m| m.class == class).nth(k).unwrap();
            (mark.at[1].1 - mark.at[0].1).abs()
        };
        for k in 0..2 {
            let one = high("cell-full", k) / given[0][k];
            for (name, part) in names.iter().zip(given) {
                let high = high(&looks[*name], k);
                assert!(near(high, part[k] * one, 1.01), "{form} {name} {k}: {high}");
            }
        }
    }
}

// Property: a month in which a part has no value has no whole and is an empty place, one with low coverage is one hatch as high
// as its whole, a seventh part goes with the last ones into "others", and the numbers print what is drawn. Source of
// truth: the row "events gone by cause" and the rules of docs/spec/web.md#charts, and the sums of the fixture.
#[test]
fn stacked_of_odd_parts() {
    let names: Vec<String> = (1..=9).map(|i| format!("cause {i}")).collect();
    let mut parts: Vec<Series<'_>> = names.iter().map(|n| one(n, whole(&[10.0; 5]))).collect();
    parts[0].values[1] = Value::None("not asked again yet");
    parts[8].values[2] = Value::Low(10.0);
    parts[8].values[4] = Value::so_far(5.0);
    let found = tags(stacked(&frame("s"), &months(), &parts).as_str());
    let rows = table(&found);
    assert_eq!(
        rows[0],
        ["2027-01", "10", "10", "10", "10", "10", "40", "90", ""]
    );
    assert_eq!(
        rows[1],
        [
            "2027-02",
            "not asked again yet",
            "10",
            "10",
            "10",
            "10",
            "40",
            "not asked again yet",
            ""
        ]
    );
    assert_eq!(rows[2][6..], ["40", "90", "low coverage"]);
    assert_eq!(rows[4][6..], ["35", "85", "so far"]);
    assert!(words(&found).contains("4 others"));
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let of = |month: &str| -> Vec<&Mark> {
            let month = said_day(month);
            marks.iter().filter(|m| m.title.contains(&month)).collect()
        };
        let high = |m: &Mark| m.at[1].1 - m.at[0].1;
        // the outline of a month that still runs is no part of it
        let sum = |month: &str| -> f64 {
            let parts = of(month).into_iter().filter(|m| m.class != "bar-part");
            parts.map(high).sum()
        };
        assert!(of("2027-02").is_empty());
        assert!(words(&at_rest(of_form(&found, form).to_vec())).contains("not asked again yet"));
        assert_eq!(
            (of("2027-03").len(), of("2027-03")[0].class.as_str()),
            (1, "hatchbox lowbar")
        );
        assert!(
            near(sum("2027-03"), sum("2027-01"), 0.1)
                && near(sum("2027-05") / sum("2027-01"), 85.0 / 90.0, 0.01)
        );
    }
    for given in [&[][..], &[one("a", Vec::new())]] {
        assert!(
            stacked(&frame("s"), &months(), given)
                .as_str()
                .contains("No period to draw.")
        );
    }
    let zero = tags(stacked(&frame("s"), &months(), &[one("a", whole(&[0.0]))]).as_str());
    assert!(
        words(&zero).contains("0 events January 2027"),
        "{}",
        words(&zero)
    );
    assert_eq!(table(&zero), [["2027-01", "0", "0"]]);
}

// Property: the name of a relay, of a series and of a row is text in a drawing, under a pointer and in the numbers, never
// markup, and a control that turns a line is written as an escape; a name of a relay that a drawing cuts is whole in the
// numbers. Source of truth: the rule of docs/spec/security.md#output, read back by a tokenizer that
// knows no template.
#[test]
fn names_are_text() {
    const HOSTILE: &str = "wss://a.example/\"><script>alert(1)</script>\u{202e}<!--'&amp;";
    let shown = HOSTILE.replace('\u{202e}', "\\u{202e}");
    let draw = |name: &str| -> Vec<String> {
        let series = [one(name, whole(&[1.0, 2.0])), one(name, whole(&[3.0, 4.0]))];
        let window = [window(0, DAY, Status::Ok)];
        let band = Band::of_method(Some(name), Method::Req, &window, 1.0);
        let relay = || Health {
            relay: name,
            days: week(),
        };
        let ranking = Ranking {
            things: "Client",
            unit: "Events",
            whole: Whole::Overlap(9),
            rows: 20,
            compared: Compared::Nothing,
        };
        let rank = Rank {
            name,
            link: Some("/stats/clients"),
            counted: None,
            value: 3,
            before: None,
        };
        let points = [(1, 0.6), (2, 1.0)];
        let curve = Curve {
            name,
            points: &points,
        };
        let cover = Cover {
            things: "relays",
            whole: "events",
            curves: &[curve, curve],
        };
        vec![
            bands(&frame("a"), dates(0, DAY), &[band]),
            health_strip(&frame("b"), 20_785, 7, &[relay(), relay()]),
            timeline(&frame("c"), 1, &[arrival(name, Method::Live, 5_000)]),
            ranked(&frame("d"), &ranking, &[rank]),
            cumulative(&frame("e"), &cover),
            multiples(&frame("f"), &months(), &series),
            stacked(&frame("g"), &months(), &series),
            sparklines(&frame("h"), &months(), &series)
                .numbers
                .to_string(),
        ]
    };
    let shape = |html: &str| -> Vec<(String, usize)> {
        let found = tags(html).into_iter();
        found.map(|t| (t.name, t.attributes.len())).collect()
    };
    for (harmless, hostile) in draw(&"x".repeat(shown.chars().count()))
        .iter()
        .zip(draw(HOSTILE))
    {
        assert_eq!(shape(harmless), shape(&hostile));
        let found = tags(hostile.as_str());
        assert!(!hostile.as_str().contains('\u{202e}'));
        assert!(words(&found).contains(&shown), "{}", words(&found));
    }
    let drawn = timeline(&frame("c"), 1, &[arrival(ONION, Method::Live, 5_000)]);
    let found = tags(drawn.as_str());
    let labels: Vec<&Tag> = found.iter().filter(|t| t.is("lab")).collect();
    assert_eq!(labels.len(), 2);
    assert!(
        labels
            .iter()
            .all(|t| t.text.starts_with("ws://b4voat") && t.text.ends_with('…'))
    );
    assert_eq!(table(&found)[0][0], ONION);
}

// Property (docs/spec/web.md#one-point): a chart over time with one value is the value with its unit and its period, and says
// what the other periods lack; several values of one period stand beside each other, each with its name; with no value at all
// it is the reason; its numbers stay the table that they are. The small chart of a headline is nothing then, for the headline
// has it. With two values it is drawn. Source of truth: the values here.
#[test]
fn a_chart_begins_with_its_second_point() {
    // 2026-12-08 05:00 UTC
    let of = |x: Axis, unit| Plot {
        x,
        period: "Hour",
        unit,
    };
    let hours = || Axis::Time {
        from_ms: 1_796_706_000_000,
        step_ms: 3_600_000,
    };
    let said = |chart: &Chart| {
        let text: Vec<String> = (tags(chart.figure.as_str()).into_iter())
            .map(|tag| tag.text)
            .collect();
        text.concat().replace('\u{a0}', " ")
    };
    let line = |values: Vec<Value>| {
        let line = Series {
            name: "memory",
            values,
        };
        chart::series(&frame("one"), &of(hours(), "MB"), &[line])
    };
    let is_drawn = |chart: &Chart| chart.figure.as_str().contains("<figure");
    let bucket = Axis::Buckets {
        names: vec!["05:00 to 06:00".to_owned()],
        log: false,
        marks: Vec::new(),
    };
    let all = [
        (
            chart::columns(
                &frame("one"),
                &of(hours(), "events"),
                &[Value::so_far(3_300.0)],
            ),
            "Events per insert day: 3,300 events 2026-12-08 05:00 UTC · so far",
        ),
        (
            chart::columns(&frame("one"), &of(hours(), "events"), &[Value::Whole(1.0)]),
            "Events per insert day: 1 event 2026-12-08 05:00 UTC",
        ),
        (
            line(vec![Value::None("not measured yet"), Value::Whole(620.0)]),
            "Events per insert day: 620 MB 2026-12-08 06:00 UTC · the rest: not measured yet",
        ),
        (
            line(vec![Value::None("not measured yet")]),
            "Events per insert day: not measured yet 2026-12-08 05:00 UTC",
        ),
        (
            line(vec![
                Value::None("not measured yet"),
                Value::None("not measured yet"),
                Value::None("no session"),
            ]),
            "Events per insert day: not measured yet; no session 2026-12-08 05:00 UTC to 2026-12-08 07:00 UTC",
        ),
        (
            chart::multiples(
                &frame("one"),
                &of(hours(), "events"),
                &[
                    one("kind 1", vec![Value::Low(12.0), Value::None("not yet")]),
                    one(
                        "kind 7",
                        vec![Value::None("no event seen"), Value::None("not yet")],
                    ),
                ],
            ),
            "Events per insert day: kind 1: 12 events; kind 7: no event seen 2026-12-08 05:00 UTC · low coverage · the rest: not yet",
        ),
        (
            chart::series(
                &frame("one"),
                &of(hours(), "keys"),
                &[
                    one("signed an event", whole(&[12.0])),
                    one("on two days or more", whole(&[4.0])),
                ],
            ),
            "Events per insert day: signed an event: 12 keys; on two days or more: 4 keys 2026-12-08 05:00 UTC",
        ),
        (
            chart::stacked(
                &frame("one"),
                &of(hours(), "events"),
                &[one("live", whole(&[3.0])), one("asked", whole(&[1.0]))],
                Looks::Data,
            ),
            "Events per insert day: live: 3 events; asked: 1 event; All: 4 events 2026-12-08 05:00 UTC",
        ),
        (
            chart::columns(&frame("one"), &of(bucket, "events"), &[Value::Whole(4.0)]),
            "Events per insert day: 4 events 05:00 to 06:00",
        ),
    ];
    for (chart, words) in &all {
        assert_eq!(said(chart), *words);
        assert!(!is_drawn(chart));
        assert!(chart.numbers.as_str().contains("05:00"));
    }
    assert!(is_drawn(&line(vec![Value::Whole(1.0), Value::Whole(2.0)])));
    let tile = chart::small(&frame("one"), &of(hours(), "events"), &whole(&[4.0]));
    assert!(tile.figure.as_str().is_empty() && tile.numbers.as_str().contains("05:00"));
}
