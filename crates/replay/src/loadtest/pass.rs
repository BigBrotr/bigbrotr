//! The pass values of load test rows 0 to 3: one table, in the order and the units of the row cells of
//! docs/EXIT.md#load-test. Each number of a cell is one item, so `loadtest::pass_values_match_exit_md` reads the cells
//! with its own parser and compares number for number.

use super::report::Measure;

/// How a measure is compared with its pass value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    AtMost,
    Below,
    AtLeast,
    Equal,
}

/// One number of a row cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    /// A number of the setup of the row: a step (× live), a time; judged by nothing.
    Setup(f64),
    /// The measures (each with `step` when set) must hold `op` against `exit × scale`: `exit` is the number as the
    /// cell writes it (50 for "50%"), `scale` turns it into the unit of the measure (0.01: a ratio).
    Pass {
        measures: &'static [&'static str],
        step: Option<u32>,
        op: Op,
        exit: f64,
        scale: f64,
    },
}

/// One row of the table: its number, its stage, its items in the order of its cell, and the text measures that it
/// needs named (`gives_way`).
pub struct Row {
    pub row: u8,
    pub stage: &'static str,
    pub test: &'static str,
    pub items: &'static [Item],
    pub named: &'static [&'static str],
}

const fn pass(measures: &'static [&'static str], step: Option<u32>, op: Op, exit: f64) -> Item {
    Item::Pass {
        measures,
        step,
        op,
        exit,
        scale: 1.0,
    }
}

const fn percent(measure: &'static [&'static str], step: Option<u32>, op: Op, exit: f64) -> Item {
    Item::Pass {
        measures: measure,
        step,
        op,
        exit,
        scale: 0.01,
    }
}

/// Rows 0 to 3 of docs/EXIT.md#load-test. Row 0 holds once per step: its measures carry each step of the run, so its
/// items have no step and match every one.
pub const ROWS: [Row; 4] = [
    Row {
        row: 0,
        stage: "v0.2",
        test: "completeness",
        items: &[
            pass(&["missing"], None, Op::Equal, 0.0),
            pass(&["extra"], None, Op::Equal, 0.0),
        ],
        named: &[],
    },
    Row {
        row: 1,
        stage: "v0.2",
        test: "1 x and 10 x live",
        items: &[
            Item::Setup(1.0),
            pass(&["collector_cores"], Some(1), Op::AtMost, 1.0),
            pass(&["clickhouse_cores"], Some(1), Op::AtMost, 2.0),
            Item::Setup(10.0),
            pass(&["live_p95_s"], Some(10), Op::AtMost, 5.0),
            percent(&["chain_epoch_max"], Some(10), Op::AtMost, 50.0),
            pass(&["parts_max"], Some(10), Op::AtMost, 100.0),
            pass(&["read_pauses"], Some(10), Op::Equal, 0.0),
        ],
        named: &[],
    },
    Row {
        row: 2,
        stage: "v0.2",
        test: "saturation",
        items: &[
            pass(&["events_per_s"], None, Op::AtLeast, 3858.0),
            pass(&["sightings_per_s"], None, Op::AtLeast, 135_000.0),
            pass(&["memory_errors"], None, Op::Equal, 0.0),
        ],
        named: &["gives_way"],
    },
    Row {
        row: 3,
        stage: "v0.2",
        test: "1 x live + unlimited history, 1 h",
        items: &[
            Item::Setup(1.0),
            Item::Setup(1.0),
            pass(&["live_p95_s"], None, Op::AtMost, 5.0),
            Item::Setup(5.0),
            percent(&["credit_spread"], None, Op::AtMost, 25.0),
            Item::Setup(10.0),
            pass(&["collector_memory_last_first"], None, Op::AtMost, 1.1),
            pass(&["history_mb_s"], None, Op::AtLeast, 18.0),
            pass(&["history_mb_s"], None, Op::AtMost, 21.0),
            pass(&["parts_max"], None, Op::Below, 600.0),
            pass(
                &["inserts_delayed", "inserts_rejected"],
                None,
                Op::Equal,
                0.0,
            ),
        ],
        named: &[],
    },
];

/// The verdict of one row.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Pass,
    /// The failed measures, each as `name [at step N] value against limit`.
    Fail(Vec<String>),
    /// A measure the run could not take: the mechanism that is missing.
    NotRun(String),
}

/// Judges `row` on the measures of the run. A measure of the row with no value makes the row `not run`, unless
/// `missing` names why first.
pub fn judge(row: &Row, measures: &[Measure], missing: Option<&str>) -> Verdict {
    if let Some(why) = missing {
        return Verdict::NotRun(why.to_owned());
    }
    let mut failed = Vec::new();
    for item in row.items {
        let Item::Pass {
            measures: names,
            step,
            op,
            exit,
            scale,
        } = *item
        else {
            continue;
        };
        let limit = exit * scale;
        for name in names {
            let found: Vec<&Measure> = measures
                .iter()
                .filter(|m| m.row == row.row.to_string() && m.name == *name)
                .filter(|m| step.is_none() || m.step == step)
                .collect();
            if found.is_empty() {
                let at = step.map_or(String::new(), |s| format!(" at {s} x"));
                return Verdict::NotRun(format!("no measure {name}{at}"));
            }
            for m in found {
                let Some(v) = m.number() else {
                    return Verdict::NotRun(format!("{name} is not a number"));
                };
                let holds = match op {
                    Op::AtMost => v <= limit,
                    Op::Below => v < limit,
                    Op::AtLeast => v >= limit,
                    Op::Equal => v == limit,
                };
                if !holds {
                    let at = m.step.map_or(String::new(), |s| format!(" at {s} x"));
                    failed.push(format!("{name}{at} {v} against {limit}"));
                }
            }
        }
    }
    for name in row.named {
        let named = measures
            .iter()
            .any(|m| m.row == row.row.to_string() && m.name == *name && m.text().is_some());
        if !named {
            return Verdict::NotRun(format!("no {name}"));
        }
    }
    if failed.is_empty() {
        Verdict::Pass
    } else {
        Verdict::Fail(failed)
    }
}
