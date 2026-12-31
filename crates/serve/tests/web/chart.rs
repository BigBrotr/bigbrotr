use bigbrotr_core::Method;

use bigbrotr_serve::web::chart::{self, Arrival, Axis, Day, Frame, Health, Plot, Rest, Value};

use crate::markup::{Tag, tags};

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
    columns(frame: &Frame<'_>, plot: &Plot<'_>, values: &[Value]);
    health_strip(frame: &Frame<'_>, first: i64, n: usize, relays: &[Health<'_>]);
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

/// A mark that states a value or a gap: its class, and its points in pixels of a box.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mark {
    pub(crate) class: String,
    at: Vec<(f64, f64)>,
    /// What the chart says of it under a pointer: the words of the target that covers its middle.
    title: String,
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

/// What a drawing has under a pointer: the target, and its words, each piece after a ` · `.
struct Hit<'a> {
    target: &'a Tag,
    words: String,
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
            words: words.join(" · "),
        });
    }
    out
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

fn near(a: f64, b: f64, by: f64) -> bool {
    (a - b).abs() <= by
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

/// The tags of one form of a figure.
fn of_form<'a>(tags: &'a [Tag], form: &str) -> &'a [Tag] {
    let from = tags.iter().position(|t| t.is(form)).unwrap();
    let ends = |t: &Tag| t.name == "/figure" || (t.is("chart-n") && form != "chart-n");
    let end = tags[from..].iter().position(ends).unwrap();
    &tags[from..from + end]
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

/// The marks of one SVG in a box `width` pixels wide that say something.
fn said(svg: &[Tag], width: f64) -> Vec<Mark> {
    let mut marks = marks(svg, "", width);
    marks.retain(|m| !m.title.is_empty());
    marks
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

const ONION: &str = "ws://b4voatfeqlwlyipnmfwwqk2fh6dryjpsvoxbl2hcsdjztoct52c63qyd.onion";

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

fn words(tags: &[Tag]) -> String {
    tags.iter().map(|t| t.text.as_str()).collect()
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
