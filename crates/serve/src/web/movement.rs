//! What the installation did over time (docs/spec/web.md#status): four charts of `bigbrotr.status.hours/1`, on one axis.

use bigbrotr_core::doc::{Last, MissingWord, StatusHour, StatusHoursDoc};

use super::blocks::{Choice, Choices, Info};
use super::chart::{self, Axis, Chart, Frame, PartOf, Plot, Series, Value};
use super::fmt::{self, DAY_MS};
use super::html::Html;

/// A period that was measured, and no live event in it.
const NO_EVENT: &str = "no live event";
/// The period of now, before the first sample of a collect that runs (docs/spec/flow.md#hours).
const NOT_MEASURED: &str = "not measured yet";
const HOUR_MS: i64 = 3_600_000;
/// The only period there is, before its first row or the first event: with no mark at all the chart would say nothing of it.
const NOT_COUNTED: &str = "not counted yet";

pub(super) struct Movement {
    pub choices: Html,
    pub charts: Vec<Moved>,
}

pub(super) struct Moved {
    pub id: &'static str,
    pub name: &'static str,
    pub info: Option<Html>,
    pub chart: Chart,
}

/// The charts of `doc`. `collects`: a collect runs, so what the period of now does not have yet comes. `to`: the address of
/// the page with another span.
pub(super) fn movement(
    doc: &StatusHoursDoc,
    collects: bool,
    to: impl Fn(&str) -> String,
) -> Movement {
    let spans = [
        ("24 hours", "day", Last::Day),
        ("30 days", "month", Last::Month),
        ("13 months", "all", Last::All),
    ];
    let spans = spans.map(|(text, word, last)| Choice {
        text: text.to_owned(),
        href: to(word),
        is_here: doc.last == last,
    });
    Movement {
        choices: Choices {
            groups: vec![("How far back", spans.into())],
        }
        .into(),
        charts: vec![
            events(doc),
            delay(doc, collects),
            disk(doc, collects),
            memory(doc, collects),
        ],
    }
}

fn axis(doc: &StatusHoursDoc) -> Axis {
    let first = doc.from_ms.div_euclid(DAY_MS);
    match doc.last {
        Last::Day => Axis::Time {
            from_ms: doc.from_ms,
            step_ms: doc.step_ms,
        },
        Last::Month => Axis::Days { first },
        Last::All => Axis::TwoWeeks { first },
    }
}

fn plot(doc: &StatusHoursDoc, unit: &'static str) -> Plot<'static> {
    Plot {
        x: axis(doc),
        period: match doc.last {
            Last::Day => "Hour",
            Last::Month => "Day",
            Last::All => "Two weeks from",
        },
        unit,
    }
}

/// The new events of each period; that of now is not over.
pub(super) fn events(doc: &StatusHoursDoc) -> Moved {
    let periods = doc.items.len();
    let of_period = u32::try_from(doc.step_ms / HOUR_MS).unwrap_or_default();
    let values = doc.items.iter().enumerate().filter_map(|(k, item)| {
        let is_now = k + 1 == periods;
        let hours = item.events_hours.unwrap_or_default();
        match item.events.map(fmt::float) {
            Some(events) if is_now => Some(Value::so_far(events)),
            // the installation began in it, or no row was written at its end
            Some(events) if hours < of_period => {
                let words = format!("{hours} of {of_period} hours counted");
                Some(Value::Part(events, PartOf::Ended(words)))
            }
            Some(events) => Some(Value::Whole(events)),
            None if periods == 1 => Some(Value::None(NOT_COUNTED)),
            // the period of now has no row yet
            None if is_now => None,
            None => Some(Value::None(MissingWord::NotRecorded.label())),
        }
    });
    let values: Vec<Value> = values.collect();
    let frame = Frame {
        id: "events",
        what: "New events",
        is_narrow: true,
    };
    Moved {
        id: "new-events",
        name: frame.what,
        info: None,
        chart: chart::columns(&frame, &plot(doc, "events"), &values),
    }
}

/// One line through the periods, from one field of each. A period with no value says `not recorded`, that of now
/// `not measured yet` while its value can still come.
fn line(
    (doc, collects): (&StatusHoursDoc, bool),
    frame: &Frame<'_>,
    unit: &'static str,
    of: impl Fn(&StatusHour) -> Option<Value>,
) -> Chart {
    let periods = doc.items.len();
    let values = doc.items.iter().enumerate().map(|(k, item)| {
        let none = if collects && k + 1 == periods {
            NOT_MEASURED
        } else {
            MissingWord::NotRecorded.label()
        };
        of(item).unwrap_or(Value::None(none))
    });
    let values = values.collect();
    let line = Series {
        name: frame.what,
        values,
    };
    chart::series(frame, &plot(doc, unit), &[line])
}

/// A line of sizes, all in one unit: in GB with one decimal, in TB with two from 1 TB on, and in whole MB where each is
/// under 1 GB. A size under one unit stays as it is, so that no small one reads as 0.
fn sizes(
    (doc, collects): (&StatusHoursDoc, bool),
    frame: &Frame<'_>,
    of: impl Fn(&StatusHour) -> Option<u64>,
) -> Chart {
    let most = doc.items.iter().filter_map(&of).max();
    let (unit, one, steps) = match most {
        Some(1_000_000_000_000..) => ("TB", 1e12, 100.0),
        Some(1_000_000_000..) | None => ("GB", 1e9, 10.0),
        Some(_) => ("MB", 1e6, 1.0),
    };
    line((doc, collects), frame, unit, |item| {
        let size = fmt::float(of(item)?) / one;
        Some(Value::Whole(if size < 1.0 {
            size
        } else {
            (size * steps).round() / steps
        }))
    })
}

fn delay(doc: &StatusHoursDoc, collects: bool) -> Moved {
    let frame = Frame {
        id: "delay",
        what: "From the relay to this page",
        is_narrow: true,
    };
    let info = Info {
        id: "delay",
        of: frame.what.to_owned(),
        text: "The time from the receipt of a live event to its row in the database, which every page reads: 95 of \
               100 events were faster. It is measured over one minute of each hour, and not in the first ten minutes after a start; a day and \
               two weeks show the highest one. History that is read later is not in it."
            .to_owned(),
    };
    Moved {
        id: "live-delay",
        name: frame.what,
        info: Some(info.into()),
        chart: line((doc, collects), &frame, "seconds", |item| {
            match (item.delay_p95_ms, item.memory_bytes) {
                (Some(ms), _) => Some(Value::Whole((fmt::float(ms) / 10.0).round() / 100.0)),
                // the memory is of the same samples
                (None, Some(_)) => Some(Value::None(NO_EVENT)),
                (None, None) => None,
            }
        }),
    }
}

fn disk(doc: &StatusHoursDoc, collects: bool) -> Moved {
    let frame = Frame {
        id: "free",
        what: "Free disk",
        is_narrow: true,
    };
    Moved {
        id: "free-disk",
        name: frame.what,
        info: None,
        chart: sizes((doc, collects), &frame, |item| item.disk_free_bytes),
    }
}

fn memory(doc: &StatusHoursDoc, collects: bool) -> Moved {
    let frame = Frame {
        id: "used-memory",
        what: "Memory of collect",
        is_narrow: true,
    };
    Moved {
        id: "collect-memory",
        name: frame.what,
        info: None,
        chart: sizes((doc, collects), &frame, |item| item.memory_bytes),
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{Links, StatusHoursFormat};

    use super::*;

    fn doc(last: Last, items: Vec<StatusHour>) -> StatusHoursDoc {
        let step_ms = if last == Last::Day { 3_600_000 } else { DAY_MS };
        StatusHoursDoc {
            format: StatusHoursFormat::V1,
            // 2026-12-08 05:30 UTC
            as_of_ms: 1_796_707_800_000,
            last,
            from_ms: 1_796_688_000_000,
            step_ms,
            items,
            links: Links::default(),
        }
    }

    fn row(events: Option<u64>) -> StatusHour {
        StatusHour {
            events,
            events_hours: events.map(|_| 1),
            delay_p95_ms: None,
            disk_free_bytes: Some(903_400_000_000),
            tables_bytes: Some(1),
            memory_bytes: Some(1_250_000_000),
        }
    }

    /// The text of `html`.
    fn words(html: &Html) -> String {
        let parts = html.as_str().split('<');
        let texts = parts.map(|part| part.split_once('>').map_or(part, |(_, text)| text));
        texts.collect()
    }

    /// The whole columns of a chart: one path has them all, each a part of its own.
    fn columns(figure: &str) -> usize {
        let paths = figure.split("<path d=\"").skip(1);
        let whole = paths.filter_map(|path| path.split_once("\" class=\"bar\""));
        whole.map(|(d, _)| d.matches('M').count()).sum()
    }

    // Property: an hour with no row is an empty place with its words, never a zero and never a point of a line; the hour of now,
    // whose events are not counted yet, has no column; and an hour with a row and no live event says so. Source of truth:
    // docs/spec/web.md#status, the rows here.
    #[test]
    fn an_hour_with_no_row_is_a_gap() {
        let items = vec![
            row(Some(40)),
            row(None),
            StatusHour::default(),
            row(Some(7)),
            row(None),
        ];
        let moved = movement(&doc(Last::Day, items), true, |word| {
            format!("/status?last={word}")
        });
        let figures = moved.charts.iter().map(|m| m.chart.figure.as_str());
        let [events, delay, disk, memory] = figures.collect::<Vec<_>>()[..] else {
            panic!("four charts")
        };
        assert!(events.contains("not recorded") && events.contains(">40<"));
        assert_eq!(columns(events), 2, "{events}");
        // the two hours between them, the second and the third of four, have their words in the middle and no mark
        let texts = events.split(r#"<text x="50%""#).skip(1);
        let mut words = texts.filter_map(|text| text.split_once("</text>"));
        assert!(
            words.any(|(text, _)| text.ends_with(">not recorded")),
            "{events}"
        );
        assert!(!events.contains("hatchbox"), "{events}");
        // no hour has a delay: the reasons, and no chart
        assert!(
            delay.contains("live event; not recorded") && !delay.contains("<figure"),
            "{delay}"
        );
        assert!(disk.contains("903.4") && memory.contains("1.3"));
        // an hour in which collect began has no disk, and its row stands
        let start = StatusHour {
            disk_free_bytes: None,
            ..row(Some(7))
        };
        let moved = movement(&doc(Last::Day, vec![start, row(None)]), true, |_| {
            String::new()
        });
        let figures = moved.charts.iter().map(|m| m.chart.figure.as_str());
        let gaps: Vec<bool> = figures.map(|f| f.contains("not recorded")).collect();
        assert_eq!(gaps, [false, false, true, false]);
        // a collect that uses 45 MB does not use 0 GB
        let small = StatusHour {
            memory_bytes: Some(45_300_000),
            ..row(None)
        };
        let moved = movement(&doc(Last::Day, vec![small, row(None)]), true, |_| {
            String::new()
        });
        let gb = moved.charts[3].chart.figure.as_str();
        assert!(gb.contains("> GB<") && gb.contains(">1.3<"), "{gb}");
        assert!(gb.contains(">0.05<"), "{gb}");
        let moved = movement(&doc(Last::Day, vec![small, small]), true, |_| String::new());
        let mb = moved.charts[3].chart.figure.as_str();
        assert!(mb.contains("> MB<") && mb.contains(">45<"), "{mb}");
        // a day with a row at both its midnights is whole, and one that began at 15:00 is a part
        let of = |hours| StatusHour {
            events_hours: Some(hours),
            ..row(Some(7))
        };
        let days = movement(&doc(Last::Month, vec![of(9), of(24), of(5)]), true, |_| {
            String::new()
        });
        let days = &days.charts[0].chart;
        assert_eq!(columns(days.figure.as_str()), 1);
        assert_eq!(
            days.figure.as_str().matches("class=\"bar-part\"").count(),
            2
        );
        let numbers = days.numbers.as_str();
        assert!(numbers.contains("9 of 24 hours counted") && numbers.contains("so far"));
        // in the first hour of a day the last count is of the day before
        let days = movement(
            &doc(Last::Month, vec![of(24), of(9), row(None)]),
            true,
            |_| String::new(),
        );
        let days = days.charts[0].chart.figure.as_str();
        assert!(
            days.contains(" in part") && !days.contains("so far"),
            "{days}"
        );
        // two weeks each from 2026-12-08 on: a tick has its month and its year
        let long = movement(&doc(Last::All, vec![row(Some(7)); 28]), true, |_| {
            String::new()
        });
        let long = long.charts[2].chart.figure.as_str();
        assert!(
            long.contains(">Dec 2026<") && long.contains(">Dec 2027<"),
            "{long}"
        );
        // a disk of more than 1 TB is in TB
        let large = StatusHour {
            disk_free_bytes: Some(3_204_600_000_000),
            ..row(None)
        };
        let moved = movement(&doc(Last::Day, vec![large, row(None)]), true, |_| {
            String::new()
        });
        let large = moved.charts[2].chart.figure.as_str();
        assert!(large.contains(">3.2<") && large.contains(">0.9<"));
        assert!(large.contains("> TB<") && !large.contains("GB"));
        // two pieces of a line, one on each side of the hour with no row
        let line = disk.split("class=\"line").next().unwrap();
        let path = line.rsplit(" d=\"").next().unwrap();
        assert_eq!(path.matches('M').count(), 2, "{path}");
    }

    // Property: the period of now with no sample yet says so where a collect runs, and `not recorded` where none does; the
    // one before it is over, and says `not recorded`. Source of truth: docs/spec/web.md#status.
    #[test]
    fn a_sample_can_still_come() {
        let none = StatusHour {
            memory_bytes: None,
            ..row(Some(7))
        };
        let said = |items: Vec<StatusHour>, collects| {
            let moved = movement(&doc(Last::Day, items), collects, |_| String::new());
            [1, 3].map(|k: usize| words(&moved.charts[k].chart.numbers))
        };
        for numbers in said(vec![none], true) {
            assert!(numbers.contains("not measured yet"), "{numbers}");
            assert!(!numbers.contains("no live event"), "{numbers}");
        }
        for numbers in said(vec![none], false) {
            assert!(!numbers.contains("not measured yet"), "{numbers}");
            assert!(numbers.contains("not recorded"), "{numbers}");
        }
        for numbers in said(vec![none, row(None)], true) {
            assert!(numbers.contains("not recorded"), "{numbers}");
            assert!(!numbers.contains("not measured yet"), "{numbers}");
        }
    }

    // Property: before the first event of an installation, and before the first row of maintain, the chart of the events
    // says that they are not counted yet: no sentence about a question, and no zero. Source of truth:
    // docs/spec/web.md#status.
    #[test]
    fn the_first_hour_is_not_counted_yet() {
        for only in [row(None), StatusHour::default()] {
            for last in [Last::Day, Last::Month, Last::All] {
                let moved = movement(&doc(last, vec![only]), true, |_| String::new());
                let events = words(&moved.charts[0].chart.figure);
                assert!(events.contains("not counted yet"), "{events}");
                assert!(!events.contains("the question names"), "{events}");
                assert!(
                    !moved.charts[0]
                        .chart
                        .figure
                        .as_str()
                        .contains("class=\"bar")
                );
            }
        }
    }
}
