//! The pass values of load test rows 0 to 7: one table, in the order and the units of the row cells of
//! docs/EXIT.md#load-test. Each number of a cell is one item, so `loadtest::pass_values_match_exit_md` reads the cells
//! with its own parser and compares number for number; a pass value that a cell writes in words ("no `ok` session")
//! is a `Check`, which has no number there.

use super::report::Measure;

/// How a measure is compared with its pass value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    AtMost,
    Below,
    AtLeast,
    Equal,
    /// The absolute value is below the limit: a change either way.
    AbsBelow,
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
    /// The measures must hold `op` against `value`, a pass value that the cell writes in words.
    Check {
        measures: &'static [&'static str],
        op: Op,
        value: f64,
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

const fn check(measures: &'static [&'static str], op: Op, value: f64) -> Item {
    Item::Check {
        measures,
        op,
        value,
    }
}

/// The parts of the cell of row 5, in its order (split at `;`): a phrase of the part and its measures, the names of
/// docs/spec/code.md#load-report. `loadtest::row5_checks_every_part` holds each against the cell.
pub const ROW5_PARTS: [(&str, &[&str]); 11] = [
    (
        "others' live p95",
        &["others_live_p95_change", "others_lag_s"],
    ),
    (
        "false signatures",
        &["sightings_false_sig", "sightings_unserved"],
    ),
    (
        "broad-filter relay",
        &["broad_filter_flagged", "broad_filter_ok_sessions"],
    ),
    (
        "leaves ids out",
        &["leave_out_not_inconsistent", "hide_not_inconsistent"],
    ),
    (
        "slow-reader relay",
        &["slow_reader_not_ended", "slow_reader_missing"],
    ),
    ("429 host", &["refuse_429_before_120s"]),
    ("rate-limited host", &["rate_limited_over_limit"]),
    (
        "5,000 events/s",
        &["flood_pause_ends_max_hour", "flood_live_closed"],
    ),
    (
        "kinds 4 and 1059",
        &["restricted_samples", "restricted_absences"],
    ),
    ("ignores `until`", &["ignore_until_paged"]),
    (
        "30-day relay",
        &["depth_limit_paged", "depth_limit_written"],
    ),
];

/// Rows 0 to 7 of docs/EXIT.md#load-test. Row 0 holds once per step and once during each of rows 3 to 7: its
/// measures carry each, so its items have no step and match every one.
pub const ROWS: [Row; 8] = [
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
    Row {
        row: 4,
        stage: "v0.2",
        test: "clickhouse stopped 60 s",
        items: &[
            Item::Setup(60.0),
            check(&["sessions_not_ended_at_stop"], Op::Equal, 0.0),
            pass(&["resume_s"], None, Op::Below, 30.0),
            check(&["epochs_lost"], Op::Equal, 0.0),
        ],
        named: &[],
    },
    Row {
        row: 5,
        stage: "v0.2",
        test: "hostile relays",
        items: &[
            Item::Pass {
                measures: &["others_live_p95_change"],
                step: None,
                op: Op::AbsBelow,
                exit: 10.0,
                scale: 0.01,
            },
            pass(&["others_lag_s"], None, Op::Below, 5.0),
            pass(
                &["sightings_false_sig", "sightings_unserved"],
                None,
                Op::Equal,
                0.0,
            ),
            check(&["broad_filter_flagged"], Op::Equal, 1.0),
            check(&["broad_filter_ok_sessions"], Op::Equal, 0.0),
            // "its NIP-77 set": a name.
            Item::Setup(77.0),
            check(
                &["leave_out_not_inconsistent", "hide_not_inconsistent"],
                Op::Equal,
                0.0,
            ),
            check(&["slow_reader_not_ended"], Op::Equal, 0.0),
            // "row 0 passes for it": a name, judged by the measure after it.
            Item::Setup(0.0),
            check(&["slow_reader_missing"], Op::Equal, 0.0),
            Item::Setup(429.0),
            Item::Setup(120.0),
            check(&["refuse_429_before_120s"], Op::Equal, 0.0),
            check(&["rate_limited_over_limit"], Op::Equal, 0.0),
            Item::Setup(5000.0),
            pass(&["flood_pause_ends_max_hour"], None, Op::AtMost, 3.0),
            check(&["flood_live_closed"], Op::Equal, 1.0),
            Item::Setup(4.0),
            Item::Setup(1059.0),
            check(
                &["restricted_samples", "restricted_absences"],
                Op::Equal,
                0.0,
            ),
            check(&["ignore_until_paged"], Op::Equal, 0.0),
            Item::Setup(30.0),
            check(
                &["depth_limit_paged", "depth_limit_written"],
                Op::Equal,
                1.0,
            ),
        ],
        named: &[],
    },
    Row {
        row: 6,
        stage: "v0.3",
        test: "id_index rebuild at 10 x live",
        items: &[
            // "at 10 × live": the setup, the writer rate over live while the rebuild runs.
            pass(&["live_x"], None, Op::AtLeast, 10.0),
            pass(&["live_p95_s"], None, Op::AtMost, 5.0),
            // The p95 is of the rebuild: it ran through the whole window of `live_p95_s`.
            check(&["rebuild_covered"], Op::Equal, 1.0),
        ],
        named: &[],
    },
    Row {
        row: 7,
        stage: "v0.3",
        test: "8 GiB volume, guards, prune",
        items: &[
            Item::Pass {
                measures: &["volume_bytes"],
                step: None,
                op: Op::Equal,
                exit: 8.0,
                scale: 1_073_741_824.0,
            },
            // The setup in words: free disk fell past the history guard, then past the collection guard.
            check(
                &["history_guard_reached", "collection_guard_reached"],
                Op::Equal,
                1.0,
            ),
            // "credit 0": a name, judged by the measure after it.
            Item::Setup(0.0),
            pass(&["credit_zero_ticks"], None, Op::AtMost, 2.0),
            check(&["live_lost_at_history"], Op::Equal, 0.0),
            check(&["live_held_at_guard"], Op::Equal, 0.0),
            pass(&["inserts_rejected"], None, Op::Equal, 0.0),
            // "frees space": at least one byte.
            check(&["prune_freed_bytes"], Op::AtLeast, 1.0),
            pass(&["resume_s"], None, Op::Below, 60.0),
            check(&["gaps_not_req"], Op::Equal, 0.0),
        ],
        named: &[],
    },
];

/// Row 17 of docs/EXIT.md#v0.3, the read load: the numbers of its pass cell in their order, on the `read` measures
/// of docs/spec/code.md#load-report (`loadtest::read_pass_values_match_exit_md`). `judge_as("read", …)` judges it.
pub const READ: Row = Row {
    row: 17,
    stage: "v0.3",
    test: "read load",
    items: &[
        pass(&["chain_p50_s"], None, Op::Below, 2.0),
        pass(&["point_p99_ms"], None, Op::AtMost, 200.0),
        pass(&["relays_of_event_p99_ms"], None, Op::AtMost, 500.0),
        pass(&["writer_sightings_per_s"], None, Op::AtLeast, 300_000.0),
        pass(&["writer_events_per_s"], None, Op::AtLeast, 20_000.0),
    ],
    named: &[],
};

/// The measures of a row, in the order of its items.
pub fn measures_of(row: &Row) -> Vec<&'static str> {
    row.items
        .iter()
        .flat_map(|i| match *i {
            Item::Setup(_) => [].as_slice(),
            Item::Pass { measures, .. } | Item::Check { measures, .. } => measures,
        })
        .copied()
        .collect()
}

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
    judge_as(&row.row.to_string(), row, measures, missing)
}

/// `judge` on the measures whose `row` is `key`: `read` for `READ`.
pub fn judge_as(key: &str, row: &Row, measures: &[Measure], missing: Option<&str>) -> Verdict {
    if let Some(why) = missing {
        return Verdict::NotRun(why.to_owned());
    }
    let mut failed = Vec::new();
    for item in row.items {
        let (names, step, op, limit) = match *item {
            Item::Setup(_) => continue,
            Item::Pass {
                measures,
                step,
                op,
                exit,
                scale,
            } => (measures, step, op, exit * scale),
            Item::Check {
                measures,
                op,
                value,
            } => (measures, None, op, value),
        };
        for name in names {
            let found: Vec<&Measure> = measures
                .iter()
                .filter(|m| m.row == key && m.name == *name)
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
                    Op::AbsBelow => v.abs() < limit,
                };
                if !holds {
                    let at = match (m.step, m.during) {
                        (Some(s), _) => format!(" at {s} x"),
                        (None, Some(r)) => format!(" during row {r}"),
                        (None, None) => String::new(),
                    };
                    failed.push(format!("{name}{at} {v} against {limit}"));
                }
            }
        }
    }
    for name in row.named {
        let named = measures
            .iter()
            .any(|m| m.row == key && m.name == *name && m.text().is_some());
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
