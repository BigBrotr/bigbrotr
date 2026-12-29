//! A matrix of relays: of the events of each row, the share that each column has too, in five steps of one ramp. Its cells
//! have one size, so a narrow box shows its numbers alone.

use std::fmt::Write as _;

use askama::Template;
use bigbrotr_core::num;

use super::{Cell, Chart, Frame, Head, figure, no_rows, table};
use crate::web::fmt;
use crate::web::html::Html;

/// The side of a cell and the step to the next one, pixels.
const SIDE: usize = 19;
const STEP: usize = 21;
/// The room for the numbers of the columns, for the names, and for the values at the end.
const TOP: usize = 20;
const NAMES: usize = 212;
const VALUES: usize = 96;
/// The characters of a name that have room.
const NAME: usize = 24;
const RAMP: [&str; 5] = ["q1", "q2", "q3", "q4", "q5"];

/// A row, which is a column too: its name, what the shares of the row are of, and a share for each column, 0 to 1; none
/// where the row meets itself.
#[derive(Clone, Debug)]
pub struct Line {
    pub name: String,
    pub value: u64,
    pub shares: Vec<Option<f64>>,
}

/// `lines` against each other. `unit`: what the values count; `key`: what a share is, in words.
pub fn matrix(frame: &Frame<'_>, (unit, key): (&str, &str), lines: &[Line]) -> Chart {
    #[derive(Template)]
    #[template(path = "chart-matrix.html")]
    struct Matrix<'a> {
        id: &'a str,
        what: &'a str,
        unit: &'a str,
        key: Html,
        width: usize,
        height: usize,
        columns: Vec<(usize, usize)>,
        rows: Vec<Row>,
    }
    struct Row {
        at: usize,
        name: String,
        name_x: usize,
        /// The line of its words.
        y: usize,
        paths: Vec<(&'static str, String)>,
        value: String,
    }
    if lines.is_empty() {
        return no_rows(frame);
    }
    let rows = lines.iter().enumerate().map(|(k, line)| {
        let top = TOP + k * STEP;
        let mut paths = RAMP.map(|class| (class, String::new()));
        for (column, share) in line.shares.iter().enumerate() {
            let place = share.and_then(|share| paths.get_mut(step(share)));
            if let Some((_, d)) = place {
                let x = NAMES + column * STEP;
                // writing into a string does not fail
                let _ = write!(d, "M{x} {top}h{SIDE}v{SIDE}h-{SIDE}z");
            }
        }
        Row {
            at: k + 1,
            name: short(&line.name),
            name_x: NAMES - 8,
            y: top + 14,
            paths: paths.into_iter().filter(|(_, d)| !d.is_empty()).collect(),
            value: fmt::count(line.value),
        }
    });
    let columns = (0..lines.len()).map(|k| (NAMES + k * STEP + SIDE / 2, k + 1));
    let body = Html::of(&Matrix {
        id: frame.id,
        what: frame.what,
        unit,
        key: fmt::said(key),
        width: NAMES + lines.len() * STEP + VALUES,
        height: TOP + lines.len() * STEP,
        columns: columns.collect(),
        rows: rows.collect(),
    });
    let head = [
        Head::Words("Relay".to_owned()),
        Head::Number(unit.to_owned()),
    ];
    let head = head
        .into_iter()
        .chain((1..=lines.len()).map(|k| Head::Number(k.to_string())));
    let numbers = lines.iter().enumerate().map(|(k, line)| {
        let name = format!("{} {}", k + 1, fmt::visible(&line.name));
        let first = [Cell::Name(name, 1), Cell::Number(fmt::count(line.value))];
        let shares = line.shares.iter().map(|share| {
            let share = share.map_or_else(String::new, whole_percent);
            Cell::Number(share)
        });
        first.into_iter().chain(shares).collect()
    });
    let numbers = table(frame, head.collect(), numbers.collect());
    figure(Html::default(), body, numbers)
}

/// The step of the ramp of a share.
fn step(share: f64) -> usize {
    let bounds = [0.2, 0.4, 0.6, 0.8];
    bounds.iter().take_while(|bound| share >= **bound).count()
}

/// `71`: a share in whole percent, for which 900 cells have room; a part never reads as none, and never as all.
fn whole_percent(share: f64) -> String {
    let percent = share * 100.0;
    match fmt::whole(percent.round()) {
        0 if share > 0.0 => "<1".to_owned(),
        100 if num::is_part(share) => ">99".to_owned(),
        percent => percent.to_string(),
    }
}

fn short(name: &str) -> String {
    let name = fmt::visible(name);
    match name.char_indices().nth(NAME) {
        Some((at, _)) => format!("{}…", name.get(..at).unwrap_or_default()),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a share stands in its step of the ramp and in its whole percent, a part never as none or as all, and the
    // row that meets itself has neither. Source of truth: the key of the chart, docs/spec/web.md#charts, by hand.
    #[test]
    fn a_share_has_its_step_and_its_percent() {
        for (share, at, percent) in [
            (0.0, 0, "0"),
            (0.004, 0, "<1"),
            (0.199, 0, "20"),
            (0.2, 1, "20"),
            (0.6, 3, "60"),
            (0.8, 4, "80"),
            (0.996, 4, ">99"),
            (0.999_999_999_999_999_9, 4, "100"),
            (1.0, 4, "100"),
        ] {
            assert_eq!(
                (step(share), &*whole_percent(share)),
                (at, percent),
                "{share}"
            );
        }
        let line = |name: &str, shares| Line {
            name: name.to_owned(),
            value: 12,
            shares,
        };
        let frame = Frame {
            id: "m",
            what: "Pairs",
            is_narrow: false,
        };
        let lines = [
            line("a.example", vec![None, Some(0.5)]),
            line("<b>.example", vec![Some(1.0), None]),
        ];
        let chart = matrix(&frame, ("events", "Shares"), &lines);
        let figure = chart.figure.as_str();
        assert_eq!(figure.matches("<path").count(), 2);
        assert!(figure.contains(r#"class="q3""#) && figure.contains(r#"class="q5""#));
        assert!(!figure.contains("<b>"));
        assert!(chart.numbers.as_str().contains("<td>50</td>"));
        assert!(
            matrix(&frame, ("events", ""), &[])
                .numbers
                .as_str()
                .is_empty()
        );
    }
}
