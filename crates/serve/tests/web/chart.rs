use std::collections::BTreeMap;
use std::process::Command;

use axum::Router;
use axum::routing::get as on_get;
use bigbrotr_core::doc::MissingWord;
use bigbrotr_serve::http::Routes;
use bigbrotr_serve::web::blocks::Source;
use bigbrotr_serve::web::chart::{
    self, Axis, Frame, Line, Part, Plot, Share, Tables, Value, columns, meter, meter_bar, series,
    sparklines,
};
use bigbrotr_serve::web::{Html, fmt, state};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value as Json;

use crate::common::{bare, get, start};
use crate::markup::{Tag, tags};

const TOP: f64 = 24.0;

fn frame(id: &str) -> Frame<'_> {
    Frame {
        id,
        what: "Events per insert day",
        source: Source::new(&["bb.event"], 1_795_874_591_000),
        tables: Tables::Closed,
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

/// A mark that states a value or a gap: its class, and its points in pixels of a box.
#[derive(Clone, Debug, PartialEq)]
struct Mark {
    class: String,
    at: Vec<(f64, f64)>,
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

/// The points of a path of `M` and `L`, one list for each piece.
fn pieces(d: &str) -> Vec<Vec<(f64, f64)>> {
    d.split('M')
        .skip(1)
        .map(|piece| {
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

/// The lines, bars, hatches and dots of the SVGs of a figure that `form` names (`chart-w`, `chart-n`; empty: a bare
/// SVG) as a browser places them in a box `width` pixels wide.
fn marks(tags: &[Tag], form: &str, width: f64) -> Vec<Mark> {
    let from = tags
        .iter()
        .position(|t| form.is_empty() || t.is(form))
        .unwrap();
    let mut out = Vec::new();
    // each open SVG: the plot in pixels, its first pixels, its scale
    let mut open: Vec<(f64, f64, f64, f64, f64)> = Vec::new();
    let mut skipped = false;
    for (i, tag) in tags.iter().enumerate().skip(from) {
        let title = || match tags.get(i + 1) {
            Some(t) if t.name == "title" => t.text.clone(),
            _ => String::new(),
        };
        let class = tag.get("class").unwrap_or_default().to_owned();
        match tag.name.as_str() {
            "/div" | "/figure" if open.is_empty() => break,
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
                            None => width - padding("pl-") - padding("pr-"),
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
                let moved = tag.get("transform").map_or(0.0, |t| {
                    let by = t
                        .strip_prefix("translate(")
                        .unwrap()
                        .strip_suffix(" 0)")
                        .unwrap();
                    by.parse().unwrap()
                });
                let at = if tag.name == "circle" {
                    vec![at(tag.px("cx"), tag.px("cy"))]
                } else {
                    let (x, w) = (along(tag, "x", plot) + moved, along(tag, "width", plot));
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
    for tag in tags[from..]
        .iter()
        .skip_while(|t| t.name != "tbody")
        .take_while(|t| t.name != "/tbody")
    {
        match tag.name.as_str() {
            "tr" => rows.push(Vec::new()),
            "td" => rows.last_mut().unwrap().push(tag.text.clone()),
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
// its place, a part by its width, and a period with no value has its words in the table and no mark but the hatch.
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
    values.insert(5, Value::Low(5_000_000.0));
    values.push(Value::Part(3_712_408.0, "until 09:14 UTC".to_owned()));
    let n = 10.0;

    // columns: each height is its value on one scale
    let found = tags(columns(&frame("c"), &days(20_785), &values).as_str());
    let rows = table(&found);
    assert_eq!(rows.len(), 10);
    assert!(rows[3][1].contains("not recorded") && rows[3].len() == 2);
    assert_eq!(rows[5][2], "low coverage");
    assert_eq!(rows[9], ["2026-12-07", "3,712,408", "until 09:14 UTC"]);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let (gaps, bars): (Vec<_>, Vec<_>) =
            marks.iter().partition(|m| m.title.contains("not recorded"));
        assert_eq!((gaps.len(), bars.len()), (1, 9), "{form}");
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
                    .starts_with(&format!("{} · {} events", row[0], row[1])),
                "{}",
                bar.title
            );
        }
    }

    // a line: each point is at the middle of its day, and as high as its value; the hatch of the low day has its height
    let lines = [Line {
        name: "seen",
        values: values.clone(),
    }];
    let found = tags(series(&frame("s"), &days(20_785), &lines).as_str());
    let rows = table(&found);
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let line: Vec<(f64, f64)> = marks
            .iter()
            .filter(|m| m.class.starts_with("line"))
            .flat_map(|m| m.at.clone())
            .collect();
        let area = marks.iter().find(|m| m.class.starts_with("area")).unwrap();
        let floor = area.at[0].1;
        let low = marks
            .iter()
            .find(|m| m.title.contains("low coverage"))
            .unwrap();
        let unit = (floor - line.iter().map(|p| p.1).fold(f64::MAX, f64::min)) / 10_425_010.0;
        let plot = 2.0 * line[0].0 * n;
        let mut points = line.iter();
        for (k, row) in rows.iter().enumerate().filter(|(_, r)| r.len() == 3) {
            let k = f64::from(u32::try_from(k).unwrap());
            let value = number(&row[1]);
            let (x, y) = if row[2] == "low coverage" {
                (f64::midpoint(low.at[0].0, low.at[1].0), low.at[0].1)
            } else {
                *points.next().unwrap()
            };
            if (k - 4.0).abs() < 0.5 {
                points.next(); // a day alone between two gaps goes to itself
            }
            assert!(near(x, (k + 0.5) / n * plot, 0.02), "{form} {row:?}: {x}");
            assert!(near(floor - y, value * unit, 0.02), "{form} {row:?}: {y}");
        }
        assert!(points.next().is_none());
    }

    // sparklines: one table for all, a column for each
    let spark = sparklines(
        &frame("p"),
        &days(20_785),
        &[("a", values.clone()), ("b", whole(&[0.5; 10]))],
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
        .filter(|r| r[1] != "not recorded" && r[3] != "low coverage")
        .collect();
    assert_eq!(line.len(), drawn.len());
    for ((_, y), row) in line.iter().zip(drawn) {
        assert!(near(20.0 - y, number(&row[1]) * unit, 0.02), "{row:?}: {y}");
        assert_eq!(row[2], "0.5");
    }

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
    "html": {n: C.figure(n, "1") for n in ("rate-24h", "ins-days", "spark-relays", "meter-coverage")},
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

// Property: for one data set, this module draws the marks of the drawer of the design, at the same places. Source of
// truth: design/study/tools/charts.py with chart_data.py, run here. The meter is compared in the smallest box of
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
        &[Line {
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
    for (k, words) in [(0, "from 14:20 UTC"), (given.len() - 1, "until 09:14 UTC")] {
        let Value::Whole(v) = given[k] else {
            panic!("no value")
        };
        given[k] = Value::Part(v, words.to_owned());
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

    let rows: Vec<(&str, Vec<Value>)> = reference["spark-relays"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row[0].as_str().unwrap(), values(&row[1])))
        .collect();
    let drawn = sparklines(&frame("s"), &days(20_785), &rows);
    let theirs = html("spark-relays");
    let starts: Vec<usize> = (0..theirs.len())
        .filter(|i| theirs[*i].is("ch-spark"))
        .collect();
    assert_eq!((drawn.lines.len(), starts.len()), (rows.len(), rows.len()));
    for ((line, from), (name, _)) in drawn.lines.iter().zip(starts).zip(&rows) {
        let end = from
            + theirs[from..]
                .iter()
                .position(|t| t.name == "/svg")
                .unwrap();
        same(
            name,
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
}

// Property: days without provenance are one hatch with their words, and no line goes from the day before them to the
// day after; a month with low coverage is a hatch as high as its value, with its words. Source of truth: "no line
// crosses a gap", "a time with no data is hatched and named" and the two meanings of a hatch in docs/spec/web.md#charts.
#[test]
fn gap_is_hatched() {
    let unrecorded = state::label(MissingWord::NotRecorded);
    assert_eq!(unrecorded, "not recorded");
    let mut values = whole(&[5.0, 6.0, 0.0, 0.0, 7.0, 8.0, 9.0]);
    values[2] = Value::None(unrecorded);
    values[3] = Value::None(unrecorded);
    let lines = [Line {
        name: "keys",
        values: values.clone(),
    }];
    let found = tags(series(&frame("d"), &days(20_785), &lines).as_str());
    for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
        let marks = marks(&found, form, width);
        let hatches: Vec<&Mark> = marks.iter().filter(|m| m.class == "hatchbox").collect();
        assert_eq!(hatches.len(), 1);
        assert_eq!(hatches[0].title, "not recorded · 2026-11-30 to 2026-12-01");
        let (from, to) = (hatches[0].at[0].0, hatches[0].at[1].0);
        let line: Vec<&Mark> = marks
            .iter()
            .filter(|m| m.class.starts_with("line"))
            .collect();
        assert_eq!(line.iter().map(|m| m.at.len()).collect::<Vec<_>>(), [2, 3]);
        for piece in marks
            .iter()
            .filter(|m| m.class.starts_with("line") || m.class.starts_with("area"))
        {
            let all_before = piece.at.iter().all(|(x, _)| *x <= from);
            let all_after = piece.at.iter().all(|(x, _)| *x >= to);
            assert!(
                all_before || all_after,
                "{form}: {piece:?} crosses {from} to {to}"
            );
        }
    }
    let words = |tags: &[Tag], text: &str| tags.iter().filter(|t| t.text == text).count();
    // over the hatch, in each of the two drawings
    let over = found
        .iter()
        .filter(|t| t.is("note") && t.text == "not recorded");
    assert_eq!(over.count(), 2);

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
        let low: Vec<&Mark> = marks.iter().filter(|m| m.class == "hatchbox").collect();
        assert_eq!(low.len(), 1);
        assert_eq!(low[0].title, "2026-10 · 20,000,000 events · low coverage");
        let highest = marks
            .iter()
            .find(|m| m.title.starts_with("2026-12"))
            .unwrap();
        let height = |m: &Mark| m.at[1].1 - m.at[0].1;
        assert!(near(height(low[0]) / height(highest), 20.0 / 58.0, 0.01));
    }
    // the key of the hatch, and the note of the table
    assert_eq!(words(&found, "low coverage"), 2);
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
        &[1.0],
        &[0.0, 0.0],
        &[7.0, 7.0, 7.0],
        &[999.0, 1000.0],
        &[0.000_4, 0.0002],
        &[1e6 - 1.0, 1e6],
        &[58_212_004.0, 55_973_081.0],
        &[9e15, 1.0],
    ];
    for values in cases {
        let line = [Line {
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
        },
        period: "Delay",
        unit: "events",
    };
    let values = whole(&[4.0, 3.0, 2.0, 1.0]);
    assert!(
        columns(&frame("b"), &buckets(true), &values)
            .as_str()
            .contains("log scale")
    );
    assert!(
        !columns(&frame("b"), &buckets(false), &values)
            .as_str()
            .contains("log scale")
    );
}

/// The texts of a form in its smallest box, `width` pixels wide: the first and the last pixel of each, from the start
/// of the figure, by the advance of the two faces at 12 px (mono 6 px, words at most 6.5 px), and its words.
fn texts(tags: &[Tag], form: &str, width: f64) -> Vec<(f64, f64, String)> {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    let form: Vec<&Tag> = tags[from..]
        .iter()
        .take_while(|t| t.name != "/div")
        .collect();
    let svg = form.iter().find(|t| t.name == "svg").unwrap();
    let padding = |side: &str| {
        let mut classes = svg.get("class").unwrap().split(' ');
        classes
            .find_map(|c| c.strip_prefix(side))
            .map_or(0.0, |v| v.parse::<f64>().unwrap())
    };
    let (left, right) = (padding("pl-"), padding("pr-"));
    let plot = width - left - right;
    assert!(plot > 0.0);
    let mut out = Vec::new();
    for (i, text) in form.iter().enumerate().filter(|(_, t)| t.name == "text") {
        let parts = form[i..].iter().take_while(|t| t.name != "/text");
        let (mut words, mut wide) = (String::new(), 0.0);
        for part in parts {
            let prose = ["u", "word", "note"].iter().any(|class| part.is(class));
            let count = f64::from(u32::try_from(part.text.chars().count()).unwrap());
            wide += count * if prose { 6.5 } else { 6.0 };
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
    out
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
            let line = |name, v| Line {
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
                for (form, width) in [("chart-w", 720.0), ("chart-n", 236.0)] {
                    let texts = texts(&found, form, width);
                    for (from, to, words) in &texts {
                        assert!(
                            *from >= 0.0 && *to <= width,
                            "{what} {form}: {words:?} from {from} to {to}"
                        );
                    }
                    for (name, v) in &ends {
                        let whole = fmt::count(format!("{v}").parse().unwrap());
                        assert!(
                            texts
                                .iter()
                                .any(|(_, _, t)| t.starts_with(name) && t.contains(&whole)),
                            "{what} {form}: {name} {whole} in {texts:?}"
                        );
                    }
                }
            }
        }
    }
}

// Property: a line says its last, its largest and its smallest value beside it, columns say the last and the largest, and
// no label of a value covers a point of a line. Source of truth: "direct label" in the rules of docs/spec/web.md#charts.
#[test]
fn values_have_labels() {
    let values = whole(&[50.0, 91.0, 40.0, 23.0, 40.0, 62.0]);
    let line = |name| Line {
        name,
        values: values.clone(),
    };
    let said = |html: Html, form: &str| -> Vec<String> {
        let found = tags(html.as_str());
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
        Line {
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

/// Every form with every kind of value, and the charts that have nothing or next to nothing to draw.
fn every_form() -> Vec<(&'static str, Html)> {
    let mixed = vec![
        Value::Whole(5.0),
        Value::None("not recorded"),
        Value::Low(3.0),
        Value::Part(2.0, "so far".to_owned()),
    ];
    let nan = whole(&[1.0, f64::NAN, f64::INFINITY, -4.0, 2.0]);
    let all_gaps = vec![Value::None("not measured by this installation"); 3];
    let inputs: [(&str, Vec<Value>); 7] = [
        ("mixed", mixed),
        ("no point", Vec::new()),
        ("one point", whole(&[7.0])),
        ("equal points", whole(&[7.0; 5])),
        ("a NaN", nan),
        ("no value", all_gaps),
        ("two years", whole(&[1e9; 731])),
    ];
    let mut out = Vec::new();
    for (name, values) in inputs {
        let two = [
            Line {
                name: "signed an event",
                values: values.clone(),
            },
            Line {
                name: "wrote a note",
                values: values.clone(),
            },
        ];
        out.push((name, columns(&frame("c"), &days(20_785), &values)));
        out.push((name, series(&frame("s"), &days(20_785), &two[..1])));
        out.push((name, series(&frame("t"), &days(20_785), &two)));
        let spark = sparklines(&frame("p"), &days(20_785), &[("relay", values)]);
        out.extend(spark.lines.into_iter().map(|line| (name, line)));
        out.push((name, spark.numbers));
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
        out.push(("meter bar", meter_bar("Coverage", &parts)));
    }
    out
}

// Property: no form writes a style, a colour or a font, or a number that is none; and a part that is not zero is at
// least 10 px wide in a box of 236 px, as is a hatch. Source of truth: the row "Charts" of docs/spec/web.md#technology
// and the layout rule of the stylesheet.
#[test]
fn geometry_is_attributes() {
    let mut narrow = 0;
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
        if found.iter().any(|t| t.is("chart-n")) && !name.starts_with("meter") {
            for gap in marks(&found, "chart-n", 236.0)
                .iter()
                .filter(|m| m.title.contains("not recorded"))
            {
                assert!(gap.at[1].0 - gap.at[0].0 >= 10.0, "{name}: {gap:?}");
            }
        }
    }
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
                &[Line {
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

    let one = marks(&line(whole(&[7.0])), "chart-w", 720.0);
    let dot = one
        .iter()
        .find(|m| m.class.starts_with("mk") || m.class == "mk")
        .unwrap();
    let piece = one.iter().find(|m| m.class.starts_with("line")).unwrap();
    assert!(near(dot.at[0].0, piece.at[0].0, 0.02) && near(dot.at[0].1, piece.at[0].1, 0.02));
    assert!(dot.at[0].1 > TOP && dot.at[0].1 < TOP + 150.0);

    let equal = marks(&line(whole(&[7.0; 5])), "chart-w", 720.0);
    let piece = equal.iter().find(|m| m.class.starts_with("line")).unwrap();
    assert_eq!(piece.at.len(), 5);
    assert!(piece.at.iter().all(|(_, y)| near(*y, piece.at[0].1, 0.001)));

    let found = line(whole(&[1.0, f64::NAN, f64::NEG_INFINITY, -4.0, 2.0]));
    let drawn = marks(&found, "chart-w", 720.0);
    assert_eq!(drawn.iter().filter(|m| m.class == "hatchbox").count(), 1);
    let rows = table(&found);
    assert!(
        rows[1..4]
            .iter()
            .all(|row| row.len() == 2 && row[1].contains("no value")),
        "{rows:?}"
    );
}

// Property: with `tables=open` every disclosure of the numbers of a page is open, and with no such parameter or
// another value none is. Source of truth: docs/spec/web.md#technology ("`?tables=open` draws every such table open").
#[tokio::test]
async fn tables_open() {
    async fn page(tables: Tables) -> Html {
        #[derive(askama::Template)]
        #[template(
            source = r#"{% extends "base.html" %}{% block main %}{% for chart in charts %}{{ chart }}{% endfor %}{% endblock %}"#,
            ext = "html"
        )]
        struct Charts {
            page: bigbrotr_serve::web::Page,
            charts: Vec<Html>,
        }
        let frame = |id| Frame {
            tables,
            ..frame(id)
        };
        let values = whole(&[1.0, 2.0]);
        let lines = [Line {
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
        Html::of(&Charts {
            page: bigbrotr_serve::web::Page::default(),
            charts: vec![
                columns(&frame("a"), &days(20_785), &values),
                series(&frame("b"), &days(20_785), &lines),
                sparklines(&frame("c"), &days(20_785), &[("relay", values.clone())]).numbers,
                chart::meter(&frame("d"), &parts),
            ],
        })
    }
    let db = TempDb::unmigrated().await;
    let web = Router::new().route("/probe/charts", on_get(page));
    let addr = start(bare(&db).await, Routes::default(), web).await;
    for (query, open) in [
        ("", 0),
        ("?tables=open", 4),
        ("?since=1&tables=open", 4),
        ("?tables=closed", 0),
        ("?tables", 0),
    ] {
        let answer = get(addr, &format!("/probe/charts{query}")).await;
        assert_eq!(answer.status, 200);
        let found = tags(answer.text());
        let numbers: Vec<&Tag> = found.iter().filter(|t| t.is("chart-nums")).collect();
        assert_eq!(numbers.len(), 4);
        assert_eq!(
            numbers.iter().filter(|t| t.get("open").is_some()).count(),
            open,
            "{query}"
        );
        // each drawing names its numbers
        for tag in found
            .iter()
            .filter(|t| t.get("role") == Some("img") && t.name != "/svg")
        {
            let id = tag.get("aria-describedby").unwrap();
            assert!(numbers.iter().any(|t| t.get("id") == Some(id)), "{id}");
            assert!(!tag.get("aria-label").unwrap().is_empty());
        }
    }
}
