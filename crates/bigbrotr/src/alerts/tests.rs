#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

use std::collections::BTreeSet;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{
    FailedTable, FailedWhy, IndexStep, RelayState, RoleState, StopReason, VerdictState,
};
use bigbrotr_core::url::canonical;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::alert_state;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::relay_status::{self, Tick};
use bigbrotr_store::pg::rows::role_status::{RoleStatus, State};
use bigbrotr_store::testkit::TempDb;

use super::*;
use crate::status::read;
use crate::status::tests::{
    NOW, at, derived, governor, hostile_relay, monitor_only, part, rows, stopped,
};

/// A row of the alerts table or of the warnings table of docs/spec/flow.md#alerts, as written; a warning has no
/// severity cell.
struct SpecRow {
    name: String,
    severity: Option<String>,
    condition: String,
    says: String,
    fix: String,
}

fn flow_md() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/flow.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The rows of the section `alerts`: a row of five cells is an alert, a row of four a warning.
fn spec_rows(flow: &str) -> Vec<SpecRow> {
    let start = flow.find("<a id=\"alerts\"></a>").unwrap();
    let end = start + flow[start..].find("<a id=\"status\"></a>").unwrap();
    flow[start..end]
        .lines()
        .filter(|l| l.starts_with("| `"))
        .map(|l| {
            let cells: Vec<String> = l
                .trim()
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_owned())
                .collect();
            let name = cells[0].trim_matches('`').to_owned();
            let (severity, rest) = match cells.len() {
                5 => (Some(cells[1].trim_matches('`').to_owned()), &cells[2..]),
                4 => (None, &cells[1..]),
                n => panic!("a row of {n} cells: {l}"),
            };
            SpecRow {
                name,
                severity,
                condition: rest[0].clone(),
                says: rest[1].clone(),
                fix: rest[2].clone(),
            }
        })
        .collect()
}

/// Where a clause of a condition cell holds, in the units of the input that the probe sets: seconds, a share, a
/// count, or bytes.
#[derive(Debug, PartialEq)]
enum Start {
    Above(f64),
    Below(f64),
    /// "credit 0": holds at 0.
    Zero,
    /// "any rejected insert": holds from 1.
    Any,
}

/// Clause `index` of `cell` (clauses are split at ", or "): its start value and its hold time in seconds, which a
/// parenthesis may follow. A multiple of `disk_free_min` is in bytes of `disk_free_min`.
fn clause(cell: &str, index: usize, disk_free_min: f64) -> (Start, u64) {
    let clause = cell.split(", or ").nth(index).unwrap();
    let (clause, hold_s) = match clause.split_once(" for ") {
        Some((c, held)) => {
            let held = held.split(" (").next().unwrap();
            let min: u64 = held.strip_suffix(" min").unwrap().parse().unwrap();
            (c, min * 60)
        }
        None => (clause, 0),
    };
    if clause.starts_with("any ") {
        return (Start::Any, hold_s);
    }
    let compared = ["> ", " > ", " above ", " older than ", " below "]
        .iter()
        .find_map(|op| {
            let at = if *op == "> " {
                clause.starts_with(op).then_some(0)?
            } else {
                clause.find(op)?
            };
            Some((op.trim(), &clause[at + op.len()..]))
        });
    let Some((op, value)) = compared else {
        assert!(clause.ends_with(" 0"), "no start value in {clause:?}");
        return (Start::Zero, hold_s);
    };
    let words: Vec<&str> = value.split_whitespace().collect();
    let number = |w: &str| -> f64 {
        match w.strip_suffix('%') {
            Some(p) => p.parse::<f64>().unwrap() / 100.0,
            None => w.parse().unwrap(),
        }
    };
    let n = number(words[0]);
    let v = match words.get(1).copied() {
        Some("s") => n,
        Some("ms") => n / 1000.0,
        Some("min") => n * 60.0,
        // "3 ticks (30 s)": the seconds in the parenthesis.
        Some("ticks") => {
            assert_eq!(words[3], "s)", "{clause:?}");
            number(words[2].trim_start_matches('('))
        }
        Some("×") => {
            assert_eq!(words[2], "`disk_free_min`", "{clause:?}");
            n * disk_free_min
        }
        _ => n,
    };
    let start = if op == "below" {
        Start::Below(v)
    } else {
        Start::Above(v)
    };
    (start, hold_s)
}

/// A row of `RoleDown` input: `role` with a heartbeat `age_ms` old and no session.
pub(super) fn role(role: &'static str, age_ms: i64) -> RoleRow {
    RoleRow {
        role,
        age_ms,
        alive: false,
        no_row: false,
        starts: false,
        held_by: None,
        engine_down: false,
        stopped: false,
        restarts: 0,
    }
}

/// `role`, whose process holds its session.
pub(super) fn late(role: &'static str, age_ms: i64) -> RoleRow {
    RoleRow {
        alive: true,
        ..self::role(role, age_ms)
    }
}

/// Each rule whose condition cell the parser reads: the eight alerts and two warnings of v0.2 (#556), `CommitSlow` of
/// v0.3 (#1895) and `DiskSyncLate`. The clause of its condition cell that the rule holds, and the input that the clause
/// names, set in the units of `Start`.
type Set = fn(&mut Inputs, f64);
const PROBES: [(&str, usize, Set); 12] = [
    ("LiveStopped", 0, |i, v| i.live_lag_p95_s = Some(v)),
    ("LiveLagHigh", 0, |i, v| i.live_lag_p95_s = Some(v)),
    ("HistoryCreditZero", 0, |i, v| i.credit = Some(v as u64)),
    ("InsertRejected", 0, |i, v| {
        i.refused = (v > 0.0).then_some(v as u64)
    }),
    ("DiskLow", 1, |i, v| i.disk_free = Some(v as u64)),
    ("ClockOffset", 0, |i, v| {
        i.clock_offset_s = Some(v.ceil() as i64)
    }),
    ("SeenOnNoOtherHigh", 0, |i, v| {
        i.shares = among_others([(7, Some(v))])
    }),
    ("RoleDown", 0, |i, v| {
        i.roles = vec![role("collect", (v * 1000.0) as i64)]
    }),
    ("PartsHigh", 0, |i, v| i.parts = Some(v)),
    ("ChainSlow", 0, |i, v| i.chain = Some(v)),
    ("CommitSlow", 0, |i, v| {
        i.commit_limit_ms = Some((v * 1000.0) as u64)
    }),
    ("DiskSyncLate", 0, |i, v| {
        i.unsynced = Some(((v * 1000.0) as i64, 1))
    }),
];

/// The rules that hold too where the rule `name` does, and at its start value: `LiveLagHigh` has a smaller one on the
/// same input as `LiveStopped`.
fn beside(name: &str) -> &'static [&'static str] {
    match name {
        "LiveStopped" => &["LiveLagHigh"],
        _ => &[],
    }
}

/// `name` and the rules `beside` it, in the order of `RULES`.
fn with_beside(name: &'static str) -> Vec<&'static str> {
    let holds = |r: &&str| *r == name || beside(name).contains(r);
    RULES.iter().map(|r| r.name).filter(holds).collect()
}

/// The names of the rules that hold on `i`, in the order of `RULES`.
fn holding(i: &Inputs) -> Vec<&'static str> {
    RULES
        .iter()
        .filter(|r| (r.condition)(i).is_some())
        .map(|r| r.name)
        .collect()
}

fn rule(name: &str) -> &'static Rule {
    super::rule(name).unwrap()
}

/// The inputs of a running, calm installation: the status rows of the `status` tests at `NOW`.
pub(super) fn calm() -> Inputs {
    inputs(
        &rows(governor(NOW, Some(part(NOW)))),
        &[],
        &derived(),
        &Beside::default(),
        NOW,
    )
    .unwrap()
}

/// The rules of v0.3 and v0.4, and `TextIndexStopped`, whose condition cell names no single start value that the parser
/// reads: the start value of each, written here by hand from the cell, as an input at it (`under`) and one past it
/// (`over`).
type Edit = fn(&mut Inputs);
const BY_HAND: [(&str, Edit, Edit); 21] = [
    (
        "CollectionPaused",
        |i| i.paused = Some(false),
        |i| i.paused = Some(true),
    ),
    (
        "EngineDown",
        |i| i.engine_silent_ms = 60_000,
        |i| i.engine_silent_ms = 60_001,
    ),
    (
        "PostgresRestarts",
        |i| i.postgres_restarts = Some(1),
        |i| i.postgres_restarts = Some(2),
    ),
    (
        "ClickHouseRestarts",
        |i| i.clickhouse_restarts = Some(1),
        |i| i.clickhouse_restarts = Some(2),
    ),
    (
        "ClickHouseBusy",
        |i| i.busy.waits = vec![("collect".into(), 60_000)],
        |i| i.busy.waits = vec![("collect".into(), 60_001), ("census".into(), 9)],
    ),
    (
        "PruneStands",
        |i| i.prune_still_ms = Some(3_600_000),
        |i| i.prune_still_ms = Some(3_600_001),
    ),
    (
        "NothingLive",
        |i| i.live = Some((1, 3)),
        |i| i.live = Some((0, 3)),
    ),
    // The two clauses: the days of the statistics, a table that is not whole.
    (
        "DerivedLag",
        |i| i.behind.get_or_insert_default().statistics_ms = 86_400_000,
        |i| i.behind.get_or_insert_default().statistics_ms = 86_400_001,
    ),
    (
        "DerivedLag",
        |i| i.behind = whole_but(&[("tags", 86_400_000)]),
        |i| i.behind = whole_but(&[("tags", 86_400_001), ("kind_day", 5)]),
    ),
    (
        "RoleLate",
        |i| i.roles = vec![late("collect", 30_000)],
        |i| i.roles = vec![late("collect", 30_001)],
    ),
    // more than 5% of the active hosts: 1 of 20 is 5%, 2 of 39 is above.
    (
        "RefusedHigh",
        |i| i.refused_hosts = (1, 20),
        |i| i.refused_hosts = (2, 39),
    ),
    (
        "BackupLate",
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(26 * 3_600_000),
                none_done: false,
                moves: false,
                chain_bad: None,
                record_bad: 0,
                late_proof: None,
            })
        },
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(26 * 3_600_000 + 1),
                none_done: false,
                moves: false,
                chain_bad: None,
                record_bad: 0,
                late_proof: None,
            })
        },
    ),
    // The second clause, a proof, with the backup itself on time; `verify::late` holds its 33 days.
    (
        "BackupLate",
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(0),
                late_proof: None,
                ..Backup::default()
            })
        },
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(0),
                late_proof: Some("1 partition".to_owned()),
                ..Backup::default()
            })
        },
    ),
    (
        "ListedRelayDown",
        |i| i.listed_down = Vec::new(),
        |i| {
            i.listed_down = vec![RelayDown {
                relay: 9,
                word: "failing",
            }]
        },
    ),
    (
        "BackupVerifyFailed",
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(0),
                none_done: false,
                moves: false,
                chain_bad: Some(0),
                record_bad: 0,
                late_proof: None,
            })
        },
        |i| {
            i.backup = Some(Backup {
                age_ms: Some(0),
                none_done: false,
                moves: false,
                chain_bad: Some(1),
                record_bad: 0,
                late_proof: None,
            })
        },
    ),
    (
        "RecordPartBroken",
        |i| i.record_parts_broken = Some(0),
        |i| i.record_parts_broken = Some(1),
    ),
    (
        "RelayMapCycle",
        |i| i.map_broken = Vec::new(),
        |i| i.map_broken = vec![7, 9],
    ),
    (
        "ScrubFailed",
        |i| i.scrub_failed = Some(0),
        |i| i.scrub_failed = Some(1),
    ),
    (
        "StatisticFailed",
        |i| i.failed = Some(vec![(failed("overlap", None), 7_199_999)]),
        |i| i.failed = Some(vec![(failed("overlap", None), 7_200_000)]),
    ),
    (
        "DiscoveryFailed",
        |i| i.failed = Some(vec![(failed("discovery", None), 7_199_999)]),
        |i| i.failed = Some(vec![(failed("discovery", None), 7_200_000)]),
    ),
    (
        "TextIndexStopped",
        |i| i.index_stop = None,
        |i| {
            i.index_stop = Some(TextIndexStop {
                reason: StopReason::Memory,
                step: IndexStep::Merge,
                at_ms: NOW,
            })
        },
    ),
];

/// The derived tables `incomplete`, each for so many ms, with nothing else behind.
pub(super) fn whole_but(incomplete: &[(&str, i64)]) -> Option<Behind> {
    let incomplete = incomplete.iter().map(|(t, ms)| ((*t).to_owned(), *ms));
    Some(Behind {
        incomplete: incomplete.collect(),
        ..Behind::default()
    })
}

// Property: `ClickHouseBusy` names each role that waits with its time, then how many statements run and take a place,
// and the users whose they are, five at most; with no answer about them it names the roles. Source of truth: the value
// in docs/spec/flow.md#alerts, worked by hand.
#[test]
fn busy_names_the_roles_and_the_users() {
    let waits = vec![
        ("collect".to_owned(), 360_000),
        ("census".to_owned(), 45_000),
    ];
    let runs = |users: &[(&str, u64)]| {
        let users = users.iter().map(|(user, n)| ((*user).to_owned(), *n));
        Some((40, users.collect()))
    };
    let value = |runs| {
        Busy {
            waits: waits.clone(),
            runs,
        }
        .value()
        .unwrap()
    };
    assert_eq!(
        value(runs(&[("default", 35), ("census", 5)])),
        "collect waits 6 min, census waits 45 s: clickhouse runs 40 of 40 statements (default 35, census 5)"
    );
    let many = [
        ("a", 9),
        ("b", 8),
        ("c", 7),
        ("d", 6),
        ("e", 5),
        ("f", 4),
        ("g", 1),
    ];
    assert_eq!(
        value(runs(&many)),
        "collect waits 6 min, census waits 45 s: clickhouse runs 40 of 40 statements (a 9, b 8, c 7, d 6, e 5 and 2 more)"
    );
    assert_eq!(value(None), "collect waits 6 min, census waits 45 s");
}

/// The hold of each rule of `BY_HAND`, in seconds, from its cell: `DerivedLag` "for 60 min", `ListedRelayDown` "for
/// 5 min", `NothingLive` "for 10 min", `RoleLate` "for 1 min", the others at once.
fn hold_by_hand(name: &str) -> u64 {
    match name {
        "DerivedLag" => 3_600,
        "ListedRelayDown" => 300,
        "NothingLive" => 600,
        "RoleLate" => 60,
        _ => 0,
    }
}

// Property: the list holds exactly the eight alerts and two warnings of v0.2, `CommitSlow`, and the rules of v0.3
// (`RefusedHigh`, `BackupLate`, `ListedRelayDown`, `BackupVerifyFailed`, `RecordPartBroken`, `ScrubFailed`,
// `EngineDown`, `NothingLive`, `RoleLate`, `CollectionPaused`), `RelayMapCycle` and `DerivedLag` of v0.4,
// `TextIndexStopped` of v0.9, `ClickHouseBusy`, `LiveStopped`, `DiskSyncLate` and `PruneStands` of v1.0, once each; each has the
// severity, what it says and the fix of its row, and the hold time and the start value of its condition: at the start
// value the condition does not hold, past it, it does; its sentence for `schema alerts` has the same numbers. Source of truth: the alerts table and the warnings table of
// docs/spec/flow.md#alerts, read from the file; the v0.2 list of #556, #1895, and the v0.3 list of its Release line.
#[test]
fn rules_match_spec() {
    // The parser on the forms of the table: a hold time, one before a parenthesis, a second clause, a multiple, the
    // seconds of the ticks.
    assert_eq!(
        clause("live lag > 5 s for 5 min", 0, 1.0),
        (Start::Above(5.0), 300)
    );
    assert_eq!(
        clause("live lag > 30 min for 5 min", 0, 1.0),
        (Start::Above(1_800.0), 300)
    );
    assert_eq!(
        clause("a limit above 5 s for 10 min (`a_ms` of b, c)", 0, 1.0),
        (Start::Above(5.0), 600)
    );
    assert_eq!(
        clause(
            "a in 14 days, or free below 2 × `disk_free_min` for 10 min",
            1,
            10.0
        ),
        (Start::Below(20.0), 600)
    );
    assert_eq!(
        clause("a row is older than 3 ticks (30 s), or b", 0, 1.0),
        (Start::Above(30.0), 0)
    );
    let spec = spec_rows(&flow_md());
    let probed: BTreeSet<&str> = PROBES
        .iter()
        .map(|p| p.0)
        .chain(BY_HAND.iter().map(|p| p.0))
        .collect();
    let names: Vec<&str> = RULES.iter().map(|r| r.name).collect();
    assert_eq!(names.iter().copied().collect::<BTreeSet<_>>(), probed);
    assert_eq!(names.len(), probed.len(), "a rule twice: {names:?}");
    let warnings: BTreeSet<&str> = spec
        .iter()
        .filter(|r| r.severity.is_none())
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(
        warnings,
        BTreeSet::from([
            "ChainSlow",
            "DiscoveryFailed",
            "PartsHigh",
            "StatisticFailed"
        ])
    );

    let base = calm();
    assert_eq!(holding(&base), Vec::<&str>::new());
    let disk_free_min = {
        let view = status::build(
            &rows(governor(NOW, Some(part(NOW)))),
            &derived().limits(),
            NOW,
        )
        .unwrap();
        view.governor.unwrap().disk_free_min_bytes as f64
    };
    for (name, index, set) in PROBES {
        let r = rule(name);
        let row = spec
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("{name}: no row in flow.md#alerts"));
        let severity = match row.severity.as_deref() {
            Some("critical") => Severity::Critical,
            Some("warn") => Severity::Warn,
            None => Severity::Warning,
            Some(s) => panic!("{name}: severity {s}"),
        };
        assert_eq!(r.severity, severity, "{name}");
        assert_eq!(r.says, row.says, "{name}");
        assert_eq!(r.fix, row.fix, "{name}");
        let (start, hold_s) = clause(&row.condition, index, disk_free_min);
        assert_eq!(r.hold_s, hold_s, "{name}");
        let sentence = clause(r.when, index, disk_free_min);
        assert_eq!(sentence, (start, hold_s), "{name}: {}", r.when);
        let (start, _) = sentence;
        let (under, over) = match start {
            Start::Above(v) => (v, v * 1.01),
            Start::Below(v) => (v, v * 0.99),
            Start::Zero => (1.0, 0.0),
            Start::Any => (0.0, 1.0),
        };
        let mut i = base.clone();
        set(&mut i, under);
        assert_eq!(holding(&i), beside(name), "{name} at {start:?}");
        set(&mut i, over);
        let holds = with_beside(name);
        assert_eq!(holding(&i), holds, "{name} past {start:?}");
    }
    // Each number of the sentence that `schema alerts` prints is one of the condition in the specification.
    let numbers = |text: &str| -> BTreeSet<String> {
        let parts = text.split(|c: char| !c.is_ascii_digit());
        parts.filter(|n| !n.is_empty()).map(str::to_owned).collect()
    };
    for r in RULES {
        let row = spec.iter().find(|s| s.name == r.name).unwrap();
        let (sentence, cell) = (numbers(r.when), numbers(&row.condition));
        assert!(sentence.is_subset(&cell), "{}: {}", r.name, r.when);
    }
    for (name, under, over) in BY_HAND {
        let r = rule(name);
        let row = spec.iter().find(|s| s.name == name).unwrap();
        let severity = match row.severity.as_deref() {
            Some("critical") => Severity::Critical,
            Some(_) => Severity::Warn,
            None => Severity::Warning,
        };
        assert_eq!(
            (r.severity, r.says, r.fix, r.hold_s),
            (
                severity,
                row.says.as_str(),
                row.fix.as_str(),
                hold_by_hand(name)
            ),
            "{name}"
        );
        // the table of the warnings has no such column
        let word = row.severity.as_deref().unwrap_or("warn");
        assert_eq!(word, r.severity.word(), "{name}");
        let held = r.when.ends_with(&format!(" for {} min", r.hold_s / 60));
        assert_eq!(held, r.hold_s > 0, "{name}: {}", r.when);
        let mut i = base.clone();
        under(&mut i);
        assert_eq!(holding(&i), Vec::<&str>::new(), "{name} at the start value");
        over(&mut i);
        assert_eq!(holding(&i), [name], "{name} past the start value");
    }
}

// Property: the anchor is the alerts page of this release (`<major>.<minor>`) with the name in lower case and a
// hyphen before each inner capital; no two rules share one. Source of truth: docs/spec/flow.md#alerts (`DiskLow` →
// `#disk-low`), docs/spec/deploy.md#monitoring (`docs/0.5/alerts#backup-late` for v0.5) and the crate version.
#[test]
fn anchor_is_kebab() {
    let version: Vec<&str> = env!("CARGO_PKG_VERSION").split('.').take(2).collect();
    let page = format!("https://bigbrotr.com/docs/{}/alerts", version.join("."));
    assert_eq!(anchor("DiskLow"), format!("{page}#disk-low"));
    assert_eq!(
        anchor("HistoryCreditZero"),
        format!("{page}#history-credit-zero")
    );
    assert_eq!(anchor("BackupLate"), format!("{page}#backup-late"));
    let all: BTreeSet<String> = RULES.iter().map(|r| anchor(r.name)).collect();
    assert_eq!(all.len(), RULES.len());
}

// Property: for each rule one input past its start value makes that rule, and no other, hold, with its value; the
// same input at the start value makes none hold. `InsertRejected` holds for one rejected insert,
// `ClockOffset` on the absolute offset, `CommitSlow` from 5001 ms; no rule holds on a value that the rows
// do not hold (no part of collect, an engine that the governor could not read, no relay with a share, no epoch
// transaction yet). Source of truth: the start values of docs/spec/flow.md#alerts and of docs/spec/flow.md#disk,
// written here by hand.
#[test]
fn conditions_at_start_values() {
    type Edit = fn(&mut Inputs);
    let cases: [(&str, Edit, Edit, &str); 14] = [
        (
            "LiveStopped",
            |i| i.live_lag_p95_s = Some(1_800.01),
            |i| i.live_lag_p95_s = Some(1_800.0),
            "live 30 min behind",
        ),
        (
            "LiveLagHigh",
            |i| i.live_lag_p95_s = Some(5.01),
            |i| i.live_lag_p95_s = Some(5.0),
            "live lag 5.01 s",
        ),
        (
            "HistoryCreditZero",
            |i| i.credit = Some(0),
            |i| i.credit = Some(1),
            "history speed 0 %",
        ),
        (
            "InsertRejected",
            |i| i.refused = Some(1),
            |i| i.refused = None,
            "1 insert refused",
        ),
        (
            "CollectionPaused",
            |i| (i.paused, i.disk_free) = (Some(true), Some(245_000_000_000)),
            |i| i.paused = Some(false),
            "245 GB free, live starts again above 14 GB",
        ),
        (
            "DiskLow",
            |i| i.disk_free = Some(20_000_000_000 - 1),
            |i| i.disk_free = Some(20_000_000_000),
            "free 20.00 GB below 20.00 GB",
        ),
        (
            "ClockOffset",
            |i| i.clock_offset_s = Some(61),
            |i| i.clock_offset_s = Some(60),
            "clock offset 61 s",
        ),
        (
            "ClockOffset",
            |i| i.clock_offset_s = Some(-61),
            |i| i.clock_offset_s = Some(-60),
            "clock offset -61 s",
        ),
        (
            "SeenOnNoOtherHigh",
            |i| i.shares = among_others([(7, Some(0.2)), (912, Some(0.2501)), (913, None)]),
            |i| i.shares = among_others([(7, Some(0.2)), (912, Some(0.25)), (913, None)]),
            "relay 912: seen on no other 25.0%",
        ),
        (
            "RoleDown",
            |i| i.roles = vec![role("collect", 30_001)],
            |i| i.roles = vec![role("collect", 30_000)],
            "collect status row 30 s old",
        ),
        (
            "PartsHigh",
            |i| i.parts = Some(301.0),
            |i| i.parts = Some(300.0),
            "parts 301",
        ),
        (
            "ChainSlow",
            |i| i.chain = Some(0.51),
            |i| i.chain = Some(0.5),
            "chain of history 51% of its epoch",
        ),
        (
            "CommitSlow",
            |i| i.commit_limit_ms = Some(5_001),
            |i| i.commit_limit_ms = Some(5_000),
            "a commit gets up to 5.1 s, 5 s is usual",
        ),
        (
            "DiskSyncLate",
            |i| i.unsynced = Some((300_001, 312_000_000)),
            |i| i.unsynced = Some((300_000, 312_000_000)),
            "no sync of the disk for 5 min; PostgreSQL keeps 312 MB of live events",
        ),
    ];
    let base = calm();
    // The `disk_free_min` of the row is 10 GB.
    assert_eq!(base.guards.unwrap().alert, 20_000_000_000);
    for (name, meets, under, value) in cases {
        let mut i = base.clone();
        meets(&mut i);
        assert_eq!(holding(&i), with_beside(name), "{name}");
        assert_eq!((rule(name).condition)(&i).as_deref(), Some(value));
        let mut i = base.clone();
        under(&mut i);
        assert_eq!(holding(&i), beside(name), "{name}");
    }
    let unread = Inputs {
        live_lag_p95_s: None,
        credit: None,
        disk_free: None,
        refused: None,
        clock_offset_s: None,
        shares: BTreeMap::from([(912, None)]),
        roles: Vec::new(),
        live: None,
        paused: None,
        parts: None,
        chain: None,
        commit_limit_ms: None,
        unsynced: None,
        ..base
    };
    assert_eq!(holding(&unread), Vec::<&str>::new());
}

// alerts::one_refusal_one_message. Property: `InsertRejected` reads the column `rejected` of the `governor` row, the
// engine counter since its start, and compares it with the reading of the tick before: the first reading fires nothing,
// and one more refused insert fires the rule. The refusals of one fault, that come in bursts with ticks between them,
// give one `firing`, with their sum, and one `resolved`, 10 min after the last one and not before. A counter below the
// last one is a server restart, and its value counts whole. The key `stages.store.rejected_inserts` of one governor
// tick is never read: a job's tick with no key, or a key of 0, loses no refusal that the column holds. Race: a maintain
// that starts again while the rule fires goes on with it and counts its 10 min from its own first tick. Source of
// truth: docs/spec/flow.md#alerts (`InsertRejected`), #status (the column is the counter since the start) and #governor
// (a value below the last one: the new value); the counters written here.
#[test]
fn one_refusal_one_message() {
    const TICK: i64 = 10_000;
    let at = |now: i64, rejected: i64, key: Option<u64>| {
        let mut g = governor(now, Some(part(now)));
        g.rejected = rejected;
        if let Some(n) = key {
            g.stages["store"]["rejected_inserts"] = n.into();
        }
        inputs(&rows(g), &[], &derived(), &Beside::default(), now).unwrap()
    };
    let value = |p: &Previous| {
        let row = p.rows().into_iter().find(|r| r.alert == "InsertRejected");
        row.and_then(|r| r.value.clone())
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    let mut prev = Previous::default();
    let mut said = Vec::new();
    // Refusals at the ticks 1, 5 and 40; the engine starts again before the last, whose counter is 2.
    let counter = |k: i64| match k {
        0 => 4,
        1..5 => 5,
        5..40 => 9,
        _ => 2,
    };
    for k in 0..=110 {
        let now = NOW + k * TICK;
        let key = [None, Some(1), Some(0)][usize::try_from(k % 3).unwrap()];
        let e = evaluate(&at(now, counter(k), key), &prev, now);
        said.extend(e.changes.iter().map(|c| (k, c.rule.name, c.row.state)));
        prev = e.next;
        match k {
            1 => assert_eq!(value(&prev).unwrap(), "1 insert refused"),
            39 => assert_eq!(value(&prev).unwrap(), "5 inserts refused"),
            40 => assert_eq!(value(&prev).unwrap(), "7 inserts refused"),
            _ => {}
        }
    }
    let name = "InsertRejected";
    assert_eq!(said, [(1, name, firing), (100, name, resolved)]);

    let e = evaluate(&at(NOW, 4, None), &Previous::default(), NOW);
    let e = evaluate(&at(NOW, 5, None), &e.next, NOW);
    let mut prev = Previous::restore(e.next.rows().into_iter().cloned().collect());
    for k in 1..=61 {
        let now = NOW + k * TICK;
        prev = evaluate(&at(now, 5, None), &prev, now).next;
        assert_eq!(prev.firing().contains(&name), k < 61, "tick {k}");
    }
}

/// What maintain reads beside the rows when collect asks each of `relays`.
pub(super) fn asked(relays: &[Listed]) -> Beside {
    Beside {
        collected: relays.iter().map(|l| l.row.tick.relay).collect(),
        hosts: relays
            .iter()
            .filter_map(|l| {
                let url = canonical(&l.url).ok()?;
                Some((u32::try_from(l.row.tick.relay).ok()?, url.host().to_owned()))
            })
            .collect(),
        ..Beside::default()
    }
}

/// The ids of ten relays more that collect asks: with them `SeenOnNoOtherHigh` exists whatever the test names.
const OTHERS: std::ops::Range<i32> = 10_000..10_010;

/// `beside` with the ten of `OTHERS`.
pub(super) fn with_others(mut beside: Beside) -> Beside {
    beside.collected.extend(OTHERS);
    beside
}

/// `shares` among those of `OTHERS`, which are alone on nothing.
pub(super) fn among_others<const N: usize>(
    shares: [(i32, Option<f64>); N],
) -> BTreeMap<i32, Option<f64>> {
    let others = OTHERS.map(|relay| (relay, Some(0.0)));
    others.chain(shares).collect()
}

// Property: `SeenOnNoOtherHigh` holds from ten relays that collect asks on, also when the shares of some are not known:
// of nine, one with more than 25% is no news. Source of truth: docs/spec/flow.md#alerts, the counts written here.
#[test]
fn few_relays_share_no_alert() {
    let holds = |others: i32| {
        let mut i = calm();
        i.shares = (1..=others).map(|relay| (relay, None)).collect();
        i.shares.insert(912, Some(1.0));
        holding(&i)
    };
    assert_eq!(holds(0), Vec::<&str>::new());
    assert_eq!(holds(8), Vec::<&str>::new());
    assert_eq!(holds(9), ["SeenOnNoOtherHigh"]);
}

/// A relay of the registry with `share` as its seen-on-no-other share.
async fn relay(db: &TempDb, url: &str, share: Option<f32>) -> i32 {
    let id = db
        .store()
        .relay_id(&canonical(url).unwrap(), "operator")
        .await
        .unwrap()
        .0;
    let id = i32::try_from(id).unwrap();
    let tick = Tick {
        seen_on_no_other: share,
        ..Tick::new(id)
    };
    relay_status::upsert_changed(db.postgres(), at(NOW - 5_000), &[tick])
        .await
        .unwrap();
    id
}

// Property: a tick reads the rows that a rule needs and gets the inputs of all rows: it leaves out the row of a relay
// that nobody asks and that counted nothing today, and takes that of a relay that is not `active` and was refused today.
// The ids are those of the `active` relays, with a list only of these. Source of truth: the inputs from every row
// (`relay_statuses`) and the registry as the census reads it.
#[tokio::test]
async fn rows_of_the_rules_are_enough() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    row::upsert(pg, &governor(NOW - 1_000, Some(part(NOW - 2_000))))
        .await
        .unwrap();
    let mut of = Vec::new();
    for (name, state, day, refused) in [
        ("asked", "active", NOW - 3 * DAY_MS, 9_i64),
        ("busy", "active", NOW, 2),
        ("recheck", "dormant", NOW, 3),
        ("old", "dormant", NOW - DAY_MS, 9),
        ("shut", "excluded", NOW - 9 * DAY_MS, 9),
    ] {
        let url = format!("wss://{name}.example.org");
        let id = relay(&db, &url, Some(0.3)).await;
        pg.execute(
            "UPDATE relay_status SET day = ($2::timestamptz AT TIME ZONE 'UTC')::date, \
               refusals_day = jsonb_build_object('429', $3::bigint) WHERE relay_url_id = $1",
            &[&id, &at(day), &refused],
        )
        .await
        .unwrap();
        pg.execute(
            "UPDATE relay_url SET state = $2 WHERE id = $1",
            &[&id, &state],
        )
        .await
        .unwrap();
        of.push((url, id));
    }
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = read(&mut c, at(NOW)).await.unwrap();
    let every = c.relay_statuses().await.unwrap();
    let needed = c.relay_statuses_of_rules(at(NOW)).await.unwrap();
    let ids = |l: &[Listed]| -> Vec<i32> { l.iter().map(|l| l.row.tick.relay).collect() };
    assert_eq!(
        (every.len(), ids(&needed)),
        (5, vec![of[0].1, of[1].1, of[2].1])
    );

    let census = db.store().census_relays().await.unwrap().relays;
    let active = census.iter().filter(|r| r.state == RelayState::Active);
    let active: Vec<RelayId> = active.map(|r| r.id).collect();
    assert_eq!(c.active_relays(None).await.unwrap(), active);
    let list = ["busy", "old", "unknown"].map(|name| format!("wss://{name}.example.org"));
    let list = list.each_ref().map(String::as_str);
    let listed = c.active_relays(Some(&list)).await.unwrap();
    assert_eq!(listed, [active[1]]);
    assert!(c.active_relays(Some(&[])).await.unwrap().is_empty());

    let collected = active.iter().map(|r| i32::try_from(r.0).unwrap());
    let beside = Beside {
        collected: collected.collect(),
        ..Beside::default()
    };
    let of_every = inputs(&rows, &every, &derived(), &beside, NOW).unwrap();
    assert_eq!(of_every.refused_hosts, (2, 2));
    assert_eq!(of_every.shares.len(), 2);
    let of_needed = inputs(&rows, &needed, &derived(), &beside, NOW).unwrap();
    assert_eq!(of_needed, of_every);
}

// Property: from the status rows in PostgreSQL, read by a login that may only read, a `governor` row with credit 0, an
// engine counter of 1 rejected insert and an epoch transaction limit of 15 s gives inputs on which `HistoryCreditZero`
// and `CommitSlow` hold and no other rule, with the counter read from the column, and no `alert_state` row is written:
// relay shares of NULL (not measured), of NaN and of 0.4% hold nothing. Source of truth: docs/spec/flow.md#alerts (the
// rules; the inputs write nothing) and #status (the column `rejected`), the rows written here.
#[tokio::test]
async fn inputs_from_status_rows() {
    let db = TempDb::new().await;
    let mut g = governor(NOW - 1_000, Some(part(NOW - 2_000)));
    g.credit = 0;
    g.rejected = 1;
    g.stages["store"]["rejected_inserts"] = 1.into();
    g.stages["store"]["commit_limit_ms"] = 15_000.into();
    row::upsert(db.postgres(), &g).await.unwrap();
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    let hostile = hostile_relay(&db).await;
    relay(&db, "wss://unmeasured.example.org", None).await;
    relay(&db, "wss://nan.example.org", Some(f32::NAN)).await;

    // A login that may only read: a write of this path would fail.
    let user = format!("{}_ro", db.name());
    db.postgres()
        .batch_execute(&format!(
            "CREATE ROLE {user} LOGIN PASSWORD 'ro'; GRANT SELECT ON ALL TABLES IN SCHEMA public TO {user}"
        ))
        .await
        .unwrap();
    let pg = db.postgres_url();
    let (scheme, rest) = pg.split_once("://").unwrap();
    let restricted = format!("{scheme}://{user}:ro@{}", rest.split_once('@').unwrap().1);
    let got = async {
        let mut c = Coordination::connect(&restricted).await?;
        let rows = read(&mut c, at(NOW)).await?;
        let relays = c.relay_statuses().await?;
        Ok::<_, bigbrotr_store::Error>((rows, relays))
    }
    .await;
    db.postgres()
        .batch_execute(&format!("DROP OWNED BY {user}; DROP ROLE {user}"))
        .await
        .unwrap();
    let (rows, relays) = got.unwrap();
    assert_eq!(relays.len(), 3);
    let hostile = relays.iter().find(|l| l.url == hostile.as_str()).unwrap();
    let i = inputs(&rows, &relays, &derived(), &asked(&relays), NOW).unwrap();
    let ages: Vec<(&str, i64)> = i.roles.iter().map(|r| (r.role, r.age_ms)).collect();
    assert_eq!(
        (i.shares[&hostile.row.tick.relay], ages, i.rejected_total),
        (
            Some(f64::from(0.004_f32)),
            vec![
                ("collect", 2_000),
                ("census", DAY_MS),
                ("maintain", DAY_MS),
                ("serve", DAY_MS)
            ],
            Some(1)
        )
    );
    // The counter alone holds no rule: `InsertRejected` needs the reading of a tick before (`Previous`).
    assert_eq!(holding(&i), ["HistoryCreditZero", "CommitSlow"]);
    let written: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM alert_state", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(written, 0);
}

// Property: the hostile and the race case of the inputs. A part of collect that `status` refuses gives no inputs. A
// relay row with a share that is not a number hides no other relay: the highest share names its relay by id, with no
// byte of any URL. A job's governor tick renews the row and keeps the part of a collect that stopped: `RoleDown` reads
// the age of the part, never of the row, and holds exactly when `status` calls collect stale; the shares are then not
// read. A governor row with no part of collect is a collect that the file runs and that never started: `RoleDown`, but not
// in the first 2 min of the installation. Source of truth: docs/spec/flow.md#alerts (`RoleDown`),
// docs/spec/flow.md#seen-on-no-other, docs/spec/flow.md#status ("at_ms older than 3 ticks (30 s) is stale"; a governor
// that no collect feeds keeps the part), docs/spec/security.md#outbound (`notify_has_no_relay_bytes`).
#[tokio::test]
async fn inputs_hostile_and_race() {
    // A part of collect that no collect writes: no inputs, as no status.
    assert!(matches!(
        inputs(
            &rows(governor(NOW, Some(serde_json::json!("garbage")))),
            &[],
            &derived(),
            &Beside::default(),
            NOW
        ),
        Err(Unread::Collect(_))
    ));
    let db = TempDb::new().await;
    let d = derived();
    // Before any collect: a job's tick writes the row with no part.
    row::upsert(db.postgres(), &governor(NOW - 1_000, None))
        .await
        .unwrap();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut rows = read(&mut c, at(NOW)).await.unwrap();
    // The tables of a new installation are there before the session of its collect, which has 2 min from then.
    for (made_ms, down) in [
        (None, true),
        (Some(NOW - 120_001), true),
        (Some(NOW - 120_000), false),
    ] {
        rows.ledger.made = made_ms.map(at);
        let i = inputs(&rows, &[], &d, &Beside::default(), NOW).unwrap();
        let value = down.then(|| "collect has no status row".to_owned());
        assert_eq!(roles_down(&i.roles), value, "{made_ms:?}");
        let rules: &[&str] = if down { &["RoleDown"] } else { &[] };
        assert_eq!(holding(&i), rules, "{made_ms:?}");
    }
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;

    let hostile = hostile_relay(&db).await;
    relay(&db, "wss://nan.example.org", Some(f32::NAN)).await;
    let flood = relay(&db, "wss://flood.example.net", Some(0.61)).await;
    let relays = c.relay_statuses().await.unwrap();
    for (part_ms, stale) in [(NOW - 30_000, false), (NOW - 30_001, true)] {
        // collect's last tick, then the job's tick with no part: the row is new, the part is old.
        row::upsert(db.postgres(), &governor(part_ms, Some(part(part_ms))))
            .await
            .unwrap();
        row::upsert(db.postgres(), &governor(NOW - 1_000, None))
            .await
            .unwrap();
        let rows = read(&mut c, at(NOW)).await.unwrap();
        let view = status::build(&rows, &d.limits(), NOW).unwrap();
        assert_eq!(
            view.doc.roles.collect.unwrap().state == RoleState::Stale,
            stale
        );
        let i = inputs(&rows, &relays, &d, &with_others(asked(&relays)), NOW).unwrap();
        let value = (rule("SeenOnNoOtherHigh").condition)(&i);
        if stale {
            // The share is one that nobody renews.
            assert_eq!(holding(&i), ["RoleDown"], "part at {part_ms}");
            assert_eq!((value, i.shares[&flood]), (None, None));
            continue;
        }
        assert_eq!(holding(&i), ["SeenOnNoOtherHigh"], "part at {part_ms}");
        let value = value.unwrap();
        assert_eq!(
            value,
            format!("flood.example.net (relay {flood}): seen on no other 61.0%")
        );
        assert!(!value.contains(hostile.host()), "{value}");
    }
}

// alerts::monitor_only_no_collect. Property: on a database with the rows of census and of maintain and no part of
// collect, a file in which every kind is `skip` fires nothing and its verdict is `ok`, before the first `governor` row,
// on the row that maintain writes, and on a row with the part of a collect that an earlier file ran and that stopped an
// hour ago; its document lists no collect. On the same rows the default file fires `RoleDown` for collect, but for one
// that never came not in the first 2 min of the installation. A census that is 31 s old fires in both. Source of truth:
// docs/spec/flow.md#alerts (`RoleDown`), docs/spec/config.md#questions (when every kind is `skip`, collect does not run).
#[tokio::test]
async fn monitor_only_no_collect() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let beat = async |c: &Coordination, role: Role, at_ms: i64| {
        let mut fields = serde_json::Map::new();
        if role == Role::Maintain {
            fields.insert(status::EVALUATED.into(), at_ms.into());
        }
        let row = RoleStatus {
            role,
            at: at(at_ms),
            state: State::Running,
            since: at(NOW - DAY_MS),
            fields,
        };
        c.upsert_role_status(&row).await.unwrap();
    };
    beat(&c, Role::Census, NOW - 5_000).await;
    beat(&c, Role::Maintain, NOW).await;
    beat(&c, Role::Serve, NOW).await;
    let judged = |rows: &Rows, keys: &FromKeys| {
        let i = inputs(rows, &[], keys, &Beside::default(), NOW).unwrap();
        let e = evaluate(&i, &Previous::default(), NOW);
        let down = e.next.rows().into_iter().find(|r| r.alert == "RoleDown");
        (e.verdict.state, down.unwrap().value.clone())
    };
    let never = "collect has no status row";
    let hour = 3_600_000;
    for (governor_row, with_collect) in [
        (None, never),
        (Some(governor(NOW, None)), never),
        (
            Some(governor(NOW, Some(part(NOW - hour)))),
            "collect status row 3600 s old",
        ),
    ] {
        if let Some(row) = &governor_row {
            row::upsert(db.postgres(), row).await.unwrap();
        }
        let mut rows = read(&mut c, at(NOW)).await.unwrap();
        for (made_ms, comes) in [
            (NOW - 120_001, false),
            (NOW - 120_000, with_collect == never),
        ] {
            rows.ledger.made = Some(at(made_ms));
            assert_eq!(judged(&rows, &monitor_only()), (VerdictState::Ok, None));
            let down = (!comes).then(|| with_collect.to_owned());
            assert_eq!(judged(&rows, &derived()).1, down, "{made_ms}");
        }
        rows.ledger.made = None;
        assert_eq!(judged(&rows, &monitor_only()), (VerdictState::Ok, None));
        assert_eq!(
            judged(&rows, &derived()),
            (VerdictState::Fail, Some(with_collect.to_owned()))
        );
        if governor_row.is_some() {
            let doc = status::build(&rows, &monitor_only().limits(), NOW)
                .unwrap()
                .doc;
            assert_eq!(doc.roles.collect, None);
            assert_eq!(doc.verdict.state, VerdictState::Ok);
        }
    }

    beat(&c, Role::Census, NOW - 31_000).await;
    let rows = read(&mut c, at(NOW)).await.unwrap();
    let census = Some("census status row 31 s old".to_owned());
    assert_eq!(judged(&rows, &monitor_only()), (VerdictState::Fail, census));
}

// Property: a rule on the values of collect that fires when every kind of the file becomes `skip` ends at the next tick,
// and the verdict is `ok` again; where the file runs a collect, the same rows do not say that it ended, so it goes on.
// Source of truth: docs/spec/flow.md#alerts ("Which roles `RoleDown` judges"), and the rows written here.
#[test]
fn rules_of_collect_end_with_it() {
    let fired = [
        ("LiveStopped", "live 9 h behind"),
        ("LiveLagHigh", "live lag 9.00 s"),
        ("HistoryCreditZero", "history speed 0 %"),
        ("SeenOnNoOtherHigh", "relay 7: seen on no other 90.0%"),
    ];
    let stored = fired.map(|(name, value)| alert_state::Alert {
        alert: name.to_owned(),
        severity: alert_state::Severity::Warn,
        state: alert_state::State::Firing,
        since: Some(at(NOW - DAY_MS)),
        value: Some(value.to_owned()),
        resolved_at: None,
        notified_at: None,
        notify_error: None,
        last_count: None,
    });
    let rows = rows(governor(NOW, Some(part(NOW - 3_600_000))));
    let beside = with_others(Beside {
        collected: BTreeSet::from([7]),
        ..Beside::default()
    });
    let after = |file: &FromKeys| {
        let i = inputs(&rows, &[], file, &beside, NOW).unwrap();
        let e = evaluate(&i, &Previous::restore(stored.to_vec()), NOW);
        let goes_on = |name: &str| {
            let on =
                |r: &&alert_state::Alert| r.alert == name && r.state == alert_state::State::Firing;
            e.next.rows().iter().any(on)
        };
        (fired.map(|(name, _)| goes_on(name)), e.verdict.state)
    };
    assert_eq!(after(&monitor_only()), ([false; 4], VerdictState::Ok));
    assert_eq!(after(&derived()), ([true; 4], VerdictState::Fail));
}

// Property: the epochs that a killed collect leaves without a sync are no fault of the disk: while it is down for 20 min
// `RoleDown` alone fires, and none follows in the minute in which its next start sends them again. With a collect that
// lives, `DiskSyncLate` fires after 5 min and the 2 min that it holds; its death then does not end it, and the first
// sync does. Source of truth: docs/spec/flow.md#alerts (`DiskSyncLate`), docs/spec/flow.md#one-message.
#[test]
fn a_dead_collect_is_no_late_sync() {
    const MIN: i64 = 60_000;
    // The changes of a run: at each tick the last tick of collect, and the age of the oldest epoch with no sync.
    let changes = |minutes: i64, of: fn(i64) -> (i64, i64)| {
        let mut prev = Previous::default();
        let mut found = Vec::new();
        for ms in (0..=minutes * MIN).step_by(10_000) {
            let (tick, unsynced) = of(ms);
            let now = NOW + ms;
            let beside = Beside {
                unsynced: (unsynced, 1),
                ..Beside::default()
            };
            let rows = rows(governor(now, Some(part(NOW + tick))));
            let i = inputs(&rows, &[], &derived(), &beside, now).unwrap();
            let e = evaluate(&i, &prev, now);
            let named = |c: &super::eval::Change| (c.rule.name, c.row.state, ms / MIN);
            let ours =
                |c: &(&str, alert_state::State, i64)| ["RoleDown", "DiskSyncLate"].contains(&c.0);
            found.extend(e.changes.iter().map(named).filter(ours));
            prev = e.next;
        }
        found
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    let killed = |ms| match ms {
        ..=1_200_000 => (0, ms),
        1_200_001..=1_260_000 => (ms, ms),
        _ => (ms, 0),
    };
    assert_eq!(
        changes(30, killed),
        [("RoleDown", firing, 0), ("RoleDown", resolved, 20)]
    );
    let hangs = |ms| match ms {
        ..=600_000 => (ms, ms),
        600_001..=1_200_000 => (600_000, ms),
        _ => (ms, 0),
    };
    assert_eq!(
        changes(30, hangs),
        [
            ("DiskSyncLate", firing, 7),
            ("RoleDown", firing, 10),
            ("RoleDown", resolved, 20),
            ("DiskSyncLate", resolved, 20),
        ]
    );
}

// Property: the share that the tick of collect writes fires `SeenOnNoOtherHigh` for its relay. 30,000 bodies that live
// made new put about 470 ids in the sample of 1 in 64: no relay has a share, the column is NULL and no alert fires.
// 100,000 put about 1,560 there: the relay alone on each of them has 100%, the other relay 0%, and one alert fires,
// `warn`, with that relay as its subject, also while no socket of it is live. The NULL of a new sample (30,000 bodies
// after a start of collect) does not end it: no share is known yet. The NULL of a sample whose 100,000 bodies are 24 h
// old does: the flood is over. Source of truth: docs/spec/flow.md#seen-on-no-other (1 id in 64, no share under 1,000
// sampled ids, when an alert ends), docs/spec/flow.md#alerts (above 25%, its severity), the counts by hand.
#[tokio::test]
async fn seen_on_no_other_fires() {
    let db = TempDb::new().await;
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    let alone = relay(&db, "wss://alone.example.net", None).await;
    let other = relay(&db, "wss://other.example.org", None).await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut prev = Previous::default();
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    for (n, bodies, ago_ms, shares, change) in [
        (0, 30_000, 0, [None, None], None),
        (1, 100_000, 0, [Some(1.0), Some(0.0)], Some(firing)),
        (2, 30_000, 0, [None, None], None),
        (3, 100_000, DAY_MS, [None, None], Some(resolved)),
    ] {
        let now = NOW + n * 10_000;
        let collect = crate::collect::Collecting::start(&db).await;
        collect.live(&[alone], bodies, at(now - ago_ms));
        let sample = collect.tick(&[alone, other], at(now)).await;
        let mut g = governor(now, Some(part(now)));
        g.stages["collect"]["no_other"] = serde_json::to_value(sample).unwrap();
        row::upsert(db.postgres(), &g).await.unwrap();
        let relays = c.relay_statuses().await.unwrap();
        let of = |relay: i32| relays.iter().find(|l| l.row.tick.relay == relay).unwrap();
        assert_eq!(
            [alone, other].map(|r| of(r).row.tick.seen_on_no_other),
            shares,
            "tick {n}"
        );
        assert_eq!(of(alone).row.tick.socket, relay_status::Socket::Backoff);
        let rows = read(&mut c, at(NOW)).await.unwrap();
        let beside = with_others(asked(&relays));
        let i = inputs(&rows, &relays, &derived(), &beside, now).unwrap();
        let e = evaluate(&i, &prev, now);
        let changes: Vec<_> = e
            .changes
            .iter()
            .map(|c| (c.rule.name, c.rule.severity.word(), c.row.state))
            .collect();
        let want: Vec<_> = change
            .map(|state| ("SeenOnNoOtherHigh", "warn", state))
            .into_iter()
            .collect();
        assert_eq!(changes, want, "tick {n}");
        if change == Some(firing) {
            assert_eq!(
                e.changes[0].row.value,
                Some(format!(
                    "alone.example.net (relay {alone}): seen on no other 100.0%"
                ))
            );
        }
        prev = e.next;
    }
}

/// The `governor` row of collect at `row_ms`, with `limit` as `stages.store.commit_limit_ms` (no key for `None`).
fn with_limit(row_ms: i64, limit: Option<serde_json::Value>) -> row::Governor {
    let mut g = governor(row_ms, Some(part(row_ms)));
    if let Some(v) = limit {
        g.stages["store"]["commit_limit_ms"] = v;
    }
    g
}

// Property: `CommitSlow` reads `commit_limit_ms` of the `store` part of the `governor` row in PostgreSQL. It holds
// exactly while the limit is above 5000 ms, so at 5000 it ends; it waits 10 min. A row with no key (no epoch
// transaction yet), and a key that is no whole number of ms (a string, a negative, a fraction, past u64, null), never
// makes it hold, nor any other rule. Over 10 min of rows at their own instants, with 3.5 min between two of them,
// it holds at every row, and at the first row at 5000 it no longer holds. A job's tick after collect stopped
// writes a `store` part with no key: the rule does not hold on a limit that no writer uses. Two readers racing an
// upsert each read one whole row, never the time of one row with the limit of another. Source of truth:
// docs/spec/flow.md#alerts (`CommitSlow`: above 5 s for 10 min), #commit-limit (the floor of 5 s, whole ms) and
// #status (`commit_limit_ms` in `store`; the upsert keeps only the part of collect), the rows written here.
#[tokio::test]
async fn commit_slow_reads_the_governor_row() {
    let db = TempDb::new().await;
    let d = derived();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    let r = rule("CommitSlow");
    assert_eq!((r.severity, r.hold_s), (Severity::Warn, 600));

    let cases: [(Option<serde_json::Value>, Option<u64>); 11] = [
        (None, None),
        (Some(serde_json::Value::Null), None),
        (Some("15000".into()), None),
        (Some((-15_000).into()), None),
        (Some(5_000.5.into()), None),
        (Some(15_000.0.into()), None),
        (Some(serde_json::json!(1e30)), None),
        (Some(0.into()), Some(0)),
        (Some(5_000.into()), Some(5_000)),
        (Some(5_001.into()), Some(5_001)),
        (Some(u64::MAX.into()), Some(u64::MAX)),
    ];
    for (key, read_back) in cases {
        row::upsert(db.postgres(), &with_limit(NOW, key.clone()))
            .await
            .unwrap();
        let i = inputs(
            &read(&mut c, at(NOW)).await.unwrap(),
            &[],
            &d,
            &Beside::default(),
            NOW,
        )
        .unwrap();
        assert_eq!(i.commit_limit_ms, read_back, "{key:?}");
        let want: &[&str] = if read_back.is_some_and(|ms| ms > 5_000) {
            &["CommitSlow"]
        } else {
            &[]
        };
        assert_eq!(holding(&i), want, "{key:?}");
    }
    let i = inputs(
        &read(&mut c, at(NOW)).await.unwrap(),
        &[],
        &d,
        &Beside::default(),
        NOW,
    )
    .unwrap();
    assert_eq!(
        (r.condition)(&i).as_deref(),
        Some("a commit gets up to 18446744073709551.7 s, 5 s is usual")
    );

    // 10 min of rows, each read at its own instant; 210 s from the row at +190 s to the next.
    let start = NOW - 700_000;
    let instants = (0..=60)
        .map(|n| start + n * 10_000)
        .filter(|ms| !(start + 200_000..start + 400_000).contains(ms));
    for ms in instants {
        row::upsert(db.postgres(), &with_limit(ms, Some(15_000.into())))
            .await
            .unwrap();
        let i = inputs(
            &read(&mut c, at(NOW)).await.unwrap(),
            &[],
            &d,
            &Beside::default(),
            ms,
        )
        .unwrap();
        assert_eq!(holding(&i), ["CommitSlow"], "at +{} ms", ms - start);
    }
    let back = start + 610_000;
    row::upsert(db.postgres(), &with_limit(back, Some(5_000.into())))
        .await
        .unwrap();
    let i = inputs(
        &read(&mut c, at(NOW)).await.unwrap(),
        &[],
        &d,
        &Beside::default(),
        back,
    )
    .unwrap();
    assert_eq!(holding(&i), Vec::<&str>::new());

    // collect's last tick, then a job's tick with no part of collect: the row keeps the part, not the limit.
    row::upsert(
        db.postgres(),
        &with_limit(NOW - 20_000, Some(15_000.into())),
    )
    .await
    .unwrap();
    row::upsert(db.postgres(), &governor(NOW - 1_000, None))
        .await
        .unwrap();
    let rows = read(&mut c, at(NOW)).await.unwrap();
    assert!(
        rows.governor
            .as_ref()
            .unwrap()
            .stages
            .get("collect")
            .is_some()
    );
    let i = inputs(&rows, &[], &d, &Beside::default(), NOW).unwrap();
    assert_eq!((i.commit_limit_ms, holding(&i)), (None, Vec::new()));

    // Two readers race an upsert from 15000 ms at NOW - 10 s to 5000 ms at NOW.
    row::upsert(
        db.postgres(),
        &with_limit(NOW - 10_000, Some(15_000.into())),
    )
    .await
    .unwrap();
    let mut other = Coordination::connect(&db.postgres_url()).await.unwrap();
    let after = with_limit(NOW, Some(5_000.into()));
    let (wrote, first, second) = tokio::join!(
        row::upsert(db.postgres(), &after),
        read(&mut c, at(NOW)),
        read(&mut other, at(NOW))
    );
    wrote.unwrap();
    for rows in [first.unwrap(), second.unwrap()] {
        let i = inputs(&rows, &[], &d, &Beside::default(), NOW).unwrap();
        let at_ms = status::build(&rows, &d.limits(), NOW)
            .unwrap()
            .governor
            .unwrap()
            .at_ms;
        assert!(
            [(NOW - 10_000, Some(15_000)), (NOW, Some(5_000))]
                .contains(&(at_ms, i.commit_limit_ms)),
            "{at_ms} {:?}",
            i.commit_limit_ms
        );
    }
}

// alerts::rules_file_matches_code. Property: every rule has a severity, a `fix` and a unique anchor `alerts#<kebab-name>`,
// and the generated Prometheus rules file holds each rule once, in the order of the list, with its severity word, what
// it says, its `fix` and its anchor, each as written in the rule; a `fix` with quotes, backticks and brackets stays one
// scalar of the file. What each rule reads is a series that a scrape of the binary gives. Source of truth:
// docs/spec/flow.md#alerts ("the generated Prometheus rules file show[s] the same
// `fix` and anchor"), the rule list, and the file parsed back line by line here.
#[test]
fn rules_file_matches_code() {
    let file = super::rules_file::rules_file();
    let mut scrape = String::new();
    let registry = crate::metrics::registry().0;
    prometheus_client::encoding::text::encode(&mut scrape, &registry).unwrap();
    let anchors: BTreeSet<String> = RULES.iter().map(|r| anchor(r.name)).collect();
    assert_eq!(anchors.len(), RULES.len());
    let mut rules = file.split("\n      - alert: ").skip(1);
    for r in RULES {
        assert!(!r.fix.is_empty() && !r.says.is_empty(), "{}", r.name);
        assert!(anchor(r.name).contains("/alerts#"), "{}", r.name);
        let block = rules
            .next()
            .unwrap_or_else(|| panic!("{}: not in the file", r.name));
        let value = |key: &str| -> String {
            let line = block
                .lines()
                .find_map(|l| l.trim().strip_prefix(&format!("{key}: ")))
                .unwrap_or_else(|| panic!("{}: no {key}", r.name));
            if line.starts_with('"') {
                serde_json::from_str(line).unwrap()
            } else {
                line.to_owned()
            }
        };
        assert_eq!(block.lines().next(), Some(r.name));
        assert_eq!(
            value("expr"),
            format!("bb_jobs_alerts_firing{{alert=\"{}\"}} == 1", r.name)
        );
        let expr = value("expr");
        let series = expr.strip_suffix("== 1").unwrap();
        assert!(scrape.lines().any(|l| l.starts_with(series)), "{series}");
        assert_eq!(value("severity"), r.severity.word());
        assert_eq!(value("summary"), r.says);
        assert_eq!(value("fix"), r.fix);
        assert_eq!(value("doc"), anchor(r.name));
    }
    assert!(
        rules.next().is_none(),
        "a rule in the file that the list lacks"
    );
    // The fix of `ClockOffset` holds parentheses and backticks.
    assert!(file.contains("(`timedatectl status`)"));
}

/// The row of a rule that fires, with no value.
fn calm_row() -> Alert {
    Alert {
        alert: "ListedRelayDown".to_owned(),
        severity: alert_state::Severity::Warn,
        state: alert_state::State::Firing,
        since: Some(at(NOW)),
        value: None,
        resolved_at: None,
        notified_at: None,
        notify_error: None,
        last_count: None,
    }
}

// alerts::names_the_relay. Property: `ListedRelayDown` and `RelayMapCycle` name a relay by its host and its id, three of
// them and then the count of the others; the id alone tells two relays of one host apart, and stands alone for a relay
// whose host is not known. The line of the log has the ids alone. Source of truth: docs/spec/flow.md#alerts, and
// docs/spec/security.md#outbound and #logs (id and host in a message, the id in a log line).
#[test]
fn names_the_relay() {
    let listed = |ids: std::ops::Range<u32>| {
        let mut i = calm();
        i.hosts = ids
            .clone()
            .map(|n| (n, "relay.example.com".into()))
            .collect();
        i.hosts.remove(&3);
        i.listed_down = ids
            .clone()
            .map(|relay| RelayDown {
                relay,
                word: "down",
            })
            .collect();
        i.map_broken = ids.collect();
        ["ListedRelayDown", "RelayMapCycle"].map(|name| (rule(name).condition)(&i))
    };
    assert_eq!(listed(1..1), [None, None]);
    let [down, broken] = listed(1..4).map(Option::unwrap);
    assert_eq!(
        down,
        "relay.example.com (relay 1) down, relay.example.com (relay 2) down, relay 3 down"
    );
    assert_eq!(
        broken,
        "relay.example.com (relay 1), relay.example.com (relay 2), relay 3"
    );
    let [down, _] = listed(4..304).map(Option::unwrap);
    assert!(
        down.ends_with("relay.example.com (relay 6) down and 297 more"),
        "{down}"
    );
    assert_eq!(
        by_id(&down),
        "relay 4 down, relay 5 down, relay 6 down and 297 more"
    );
    assert_eq!(by_id(&broken), "relay 1, relay 2, relay 3");
    // its fix is a whole command, with the number of the first one
    let mut row = calm_row();
    row.value = Some(down);
    assert_eq!(
        fix(rule("ListedRelayDown"), &row),
        ["bigbrotr relay show 4"]
    );
    for same in [
        "",
        "relay 7: seen on no other 90.0%",
        "free 20.00 GB below 20.00 GB",
        "a (relay 7",
    ] {
        assert_eq!(by_id(same), same);
    }
}

// Property: every `critical` rule is a message, no warning is one, and of the `warn` rules those that the specification
// names. Source of truth: docs/spec/flow.md#sent, read from the file.
#[test]
fn the_messages_of_the_spec() {
    let flow = flow_md();
    let (_, after) = flow.split_once("until somebody does something: ").unwrap();
    let named = after.split_once('.').unwrap().0;
    let named: BTreeSet<&str> = named.split('`').skip(1).step_by(2).collect();
    for r in RULES {
        let sends = match r.severity {
            Severity::Critical => true,
            Severity::Warn => named.contains(r.name),
            Severity::Warning => false,
        };
        assert_eq!(r.sends, sends, "{}", r.name);
    }
    assert!(
        named
            .iter()
            .all(|name| rule(name).severity == Severity::Warn)
    );
}

// Property: `DerivedLag` names three of the tables that are not whole for more than 24 h, the oldest first, and the count
// of the others: after a restore each of them waits. Source of truth: the tables and times written here.
#[test]
fn derived_lag_names_three() {
    let mut i = calm();
    let late = |h: i64| h * 3_600_000;
    i.behind = whole_but(&[
        ("by_time", late(50)),
        ("tags", late(40)),
        ("id_index", late(30)),
        ("kind_day", late(26)),
        ("relay_day", late(25)),
        ("author_day", late(23)),
    ]);
    assert_eq!(
        (rule("DerivedLag").condition)(&i).as_deref(),
        Some("by_time, tags, id_index and 2 more not whole for 2 d 2 h")
    );
}

/// `table` failed for want of memory, or waits for the table `waits_for`.
pub(crate) fn failed(table: &str, waits_for: Option<&str>) -> FailedTable {
    FailedTable {
        table: table.to_owned(),
        waits_for: waits_for.map(str::to_owned),
        why: FailedWhy::Memory,
        reason: "there was not enough memory for it".to_owned(),
        months: Vec::new(),
        since_ms: NOW,
        tries: 3,
        tried_ms: NOW,
        next_ms: None,
    }
}

// Property: `StatisticFailed` names the first table that failed for 2 h, how long and why, and counts the others that
// failed so long: not one that failed later, not one that only waits, and not the discovery of relays, which has a
// warning of its own. Source of truth: docs/spec/flow.md#failed-statistic,
// the tables and times written here.
#[test]
fn a_failed_statistic_is_named() {
    let mut i = calm();
    let hour = 3_600_000;
    i.failed = Some(vec![
        (failed("overlap", None), 3 * hour + 300_000),
        (failed("zap_month", None), 2 * hour),
        (failed("kind_day", None), hour),
        (failed("replication_month", Some("overlap")), 3 * hour),
        (failed("discovery", None), 4 * hour),
    ]);
    assert_eq!(
        (rule("DiscoveryFailed").condition)(&i).as_deref(),
        Some("discovery failed for 4 h: there was not enough memory for it")
    );
    assert_eq!(
        (rule("StatisticFailed").condition)(&i).as_deref(),
        Some("overlap and 1 more failed for 3 h 5 min: there was not enough memory for it")
    );
    i.failed = Some(vec![(
        failed("replication_month", Some("overlap")),
        3 * hour,
    )]);
    assert_eq!((rule("StatisticFailed").condition)(&i), None);
}
