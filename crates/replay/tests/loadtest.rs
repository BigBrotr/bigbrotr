//! The load test harness against its sources of truth: the table of docs/EXIT.md#load-test, read by a parser of
//! this file, and the record tables of the migrations on the ClickHouse of compose.yaml.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_replay::loadtest::ch::Ch;
use bigbrotr_replay::loadtest::pass::{self, Item, Op, ROW5_PARTS, ROWS, Verdict};
use bigbrotr_replay::loadtest::report::Measure;
use bigbrotr_replay::loadtest::stack::Container;
use bigbrotr_replay::loadtest::{oom, row4, row7, stack};
use serde_json::json;

const EXIT: &str = include_str!("../../../docs/EXIT.md");
const CODE: &str = include_str!("../../../docs/spec/code.md");
const RECORD_DDL: &str = concat!(
    include_str!("../../../migrations/clickhouse/0001_record.sql"),
    include_str!("../../../migrations/clickhouse/statistics.sql")
);

/// The cells of the rows of the table under `<a id="load-test"></a>`: `(row, stage, cell)`.
fn exit_rows() -> Vec<(u8, String, String)> {
    let table = EXIT
        .split("<a id=\"load-test\"></a>")
        .nth(1)
        .expect("docs/EXIT.md has the anchor load-test");
    table
        .lines()
        .skip_while(|l| !l.starts_with('|'))
        .take_while(|l| l.starts_with('|'))
        .filter_map(|l| {
            let cells: Vec<&str> = l.trim_matches('|').split('|').map(str::trim).collect();
            let row = cells.first()?.parse().ok()?;
            Some((row, cells.get(1)?.to_string(), cells.get(2)?.to_string()))
        })
        .collect()
}

/// The numbers of a cell in their order: `3,858` is one number, `1.1` one, `50%` is 50.
fn numbers(cell: &str) -> Vec<f64> {
    let chars: Vec<char> = cell.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Digits inside a word (`p95`, `NIP-77` is not one) name something; they are no value.
        if i > 0 && chars[i - 1].is_ascii_alphabetic() {
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            continue;
        }
        let mut text = String::new();
        while i < chars.len() {
            let c = chars[i];
            let next_digit = chars.get(i + 1).is_some_and(char::is_ascii_digit);
            if c.is_ascii_digit() {
                text.push(c);
            } else if c == ',' && next_digit && chars.get(i + 4).is_none_or(|c| !c.is_ascii_digit())
            {
                // A thousands separator: three digits follow, then no digit.
            } else if c == '.' && next_digit {
                text.push(c);
            } else {
                break;
            }
            i += 1;
        }
        out.push(text.parse().unwrap());
    }
    out
}

// Property: every pass value and setup number the harness uses for rows 0 to 7 is the number of the cell of
// docs/EXIT.md#load-test at the same place, and the stage is the cell's. Source of truth: the table, read here by a
// parser that shares no code with the harness.
#[test]
fn pass_values_match_exit_md() {
    let exit = exit_rows();
    assert_eq!(exit.len(), 8, "rows 0 to 7 of the table");
    assert_eq!(
        numbers("at least 3,858 events/s, live p95 ≤ 1.1 ×, 50%"),
        vec![3858.0, 1.1, 50.0]
    );
    for row in &ROWS {
        let (_, stage, cell) = exit
            .iter()
            .find(|(r, _, _)| *r == row.row)
            .unwrap_or_else(|| panic!("row {} in docs/EXIT.md", row.row));
        assert_eq!(stage, row.stage, "stage of row {}", row.row);
        let ours: Vec<f64> = row
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Setup(n) => Some(*n),
                Item::Pass { exit, .. } => Some(*exit),
                // A pass value that the cell writes in words has no number there.
                Item::Check { .. } => None,
            })
            .collect();
        assert_eq!(ours, numbers(cell), "row {}: {cell}", row.row);
    }
}

/// The measure names of row `row` in the table of docs/spec/code.md#load-report: each name in backticks of its cell
/// in its order (a measure name has an underscore; a value such as `inconsistent` has none).
fn code_md_measures(row: &str) -> Vec<String> {
    let table = CODE
        .split("<a id=\"load-report\"></a>")
        .nth(1)
        .expect("docs/spec/code.md has the anchor load-report");
    let head = format!("| `{row}` |");
    let line = table
        .lines()
        .find(|l| l.starts_with(&head))
        .unwrap_or_else(|| panic!("row {row} in the measures table"));
    line[head.len()..]
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|w| {
            w.contains('_')
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(str::to_owned)
        .collect()
}

/// A value of a measure that holds `op` against `limit`, or with `holds` false one that fails it.
fn value(op: Op, limit: f64, holds: bool) -> f64 {
    match (op, holds) {
        (Op::Equal | Op::AtMost | Op::AtLeast, true) => limit,
        (Op::Below, true) => limit - 1.0,
        (Op::AbsBelow, true) => -limit / 2.0,
        (Op::Equal | Op::AtMost | Op::Below, false) => limit + 1.0,
        (Op::AtLeast, false) => limit - 1.0,
        (Op::AbsBelow, false) => -limit * 2.0,
    }
}

/// The measures of `row`, each at a value that holds its item, but `failing` at one that fails it.
fn measures(row: u8, failing: &str) -> Vec<Measure> {
    let r = ROWS.iter().find(|r| r.row == row).unwrap();
    let mut out = Vec::new();
    for item in r.items {
        let (names, op, limit) = match *item {
            Item::Setup(_) => continue,
            Item::Pass {
                measures,
                op,
                exit,
                scale,
                ..
            } => (measures, op, exit * scale),
            Item::Check {
                measures,
                op,
                value,
            } => (measures, op, value),
        };
        for name in names {
            out.push(Measure::new(
                row,
                None,
                name,
                json!(value(op, limit, *name != failing)),
            ));
        }
    }
    out
}

// Property: the harness holds one named check per part of row 5 of docs/EXIT.md#load-test: the cell, split at `;`,
// has the parts of `ROW5_PARTS` in their order, their measures are those of the items of row 5 in that order and
// the names of row 5 of docs/spec/code.md#load-report; each measure at its pass value passes the row, and each one
// alone at a failing value fails the row with its name and no other. The same for rows 4, 6 and 7. Source of truth:
// the two documents, read here by a parser that shares no code with the harness.
#[test]
fn row5_checks_every_part() {
    let (_, _, cell) = exit_rows().into_iter().find(|(r, _, _)| *r == 5).unwrap();
    let parts: Vec<&str> = cell.split(';').map(str::trim).collect();
    assert_eq!(parts.len(), ROW5_PARTS.len(), "{cell}");
    for (part, (phrase, _)) in parts.iter().zip(ROW5_PARTS) {
        assert!(part.contains(phrase), "{part:?} does not name {phrase:?}");
    }
    let by_parts: Vec<&str> = ROW5_PARTS
        .iter()
        .flat_map(|(_, m)| m.iter().copied())
        .collect();
    for row in [4, 5, 6, 7] {
        let r = ROWS.iter().find(|r| r.row == row).unwrap();
        let names = pass::measures_of(r);
        assert_eq!(names, code_md_measures(&row.to_string()), "row {row}");
        if row == 5 {
            assert_eq!(names, by_parts);
        }
        assert_eq!(
            pass::judge(r, &measures(row, ""), None),
            Verdict::Pass,
            "row {row}"
        );
        for name in &names {
            let Verdict::Fail(why) = pass::judge(r, &measures(row, name), None) else {
                panic!("row {row} passes with {name} failing");
            };
            assert_eq!(why.len(), 1, "{why:?}");
            assert!(why[0].starts_with(&format!("{name} ")), "{why:?}");
        }
        // A measure that the run could not take leaves the row not run, never passed.
        let mut short = measures(row, "");
        short.pop();
        assert!(matches!(pass::judge(r, &short, None), Verdict::NotRun(_)));
    }
}

/// `t_<unix seconds>_<16 hex digits>`, the name rule of AGENTS.md, as `fresh_name` of the store testkit makes it: the
/// random keys of `RandomState` (new keys per process, a different hasher per call) over a counter of this process.
/// Seconds and nanoseconds alone are no rule: two tests on two threads can read the same clock.
fn fresh_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let random =
        RandomState::new().hash_one((NEXT.fetch_add(1, Ordering::Relaxed), std::process::id()));
    format!("t_{unix}_{random:016x}")
}

/// The name rule of AGENTS.md, written out: `t_`, decimal seconds, `_`, 16 lowercase hex digits (64 random bits).
fn follows_name_rule(name: &str) -> bool {
    let Some((secs, random)) = name.strip_prefix("t_").and_then(|r| r.split_once('_')) else {
        return false;
    };
    !secs.is_empty()
        && secs.bytes().all(|b| b.is_ascii_digit())
        && random.len() == 16
        && random
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn database_names_differ() {
    // 64 threads that start together and each make 157 names: at least 10,000 names, made at the same time.
    let start = std::sync::Barrier::new(64);
    let names: Vec<String> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..64)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    (0..157).map(|_| fresh_name()).collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    assert!(names.len() >= 10_000);
    let distinct: HashSet<&String> = names.iter().collect();
    assert_eq!(
        distinct.len(),
        names.len(),
        "two threads took the same name"
    );
    for name in &names {
        assert!(follows_name_rule(name), "{name}");
    }
    // The rule itself: the old form of seconds and nanoseconds fails it, and so does a short random part.
    assert!(!follows_name_rule("t_1765000000_123456789"));
    assert!(!follows_name_rule("t_1765000000_00ff"));
    assert!(follows_name_rule("t_1765000000_0123456789abcdef"));
    // A database that TempCh creates on ClickHouse follows the rule too; TempCh and limited_container both call fresh_name.
    let db = TempCh::new();
    assert!(follows_name_rule(&db.name), "{}", db.name);
}

/// A database of its own on the ClickHouse of compose.yaml, removed at the end.
struct TempCh {
    ch: Ch,
    name: String,
}

/// The ClickHouse of compose.yaml, or the one of `BB_TEST_CLICKHOUSE`.
fn ch_url() -> String {
    std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned())
}

impl TempCh {
    fn new() -> TempCh {
        let ch = Ch::parse(&ch_url()).unwrap();
        let name = fresh_name();
        ch.query(&format!("CREATE DATABASE {name}")).unwrap();
        TempCh { ch, name }
    }

    /// The `CREATE TABLE` of `table` from the migration, in this database.
    fn table(&self, table: &str) {
        let head = format!("CREATE TABLE IF NOT EXISTS {table} (");
        let code: String = RECORD_DDL
            .lines()
            .map(|l| l.split("--").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let ddl = code
            .split(';')
            .find(|s| s.contains(&head))
            .unwrap_or_else(|| panic!("{table} in migrations/clickhouse/"));
        // the kinds of a table that is cut by them, as `migrate` writes them
        let restricted = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
        let ddl = ddl
            .replace(&head, &format!("CREATE TABLE {}.{table} (", self.name))
            .replace("{restricted_kinds}", &restricted);
        self.ch.query(&ddl).unwrap();
    }
}

impl Drop for TempCh {
    fn drop(&mut self) {
        let _ = self
            .ch
            .query(&format!("DROP DATABASE IF EXISTS {}", self.name));
    }
}

const T0: u64 = 1_800_000_000_000;

/// The bounds of row 0 on the ClickHouse of the tests, with joins of `join` bytes: at a small bound they go to disk.
fn joins_of(ch: &Ch, join: u64) -> row0::Bound {
    row0::Bound {
        join,
        ..row0::server_bound(ch).unwrap()
    }
}

fn sighting(db: &str, relay: u32, id: u8, method: &str, ms: u64) -> String {
    format!(
        "INSERT INTO {db}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES (1700000000, unhex('{}'), {relay}, '{method}', 0, fromUnixTimestamp64Milli({ms}), 1, 1)",
        format!("{id:02x}").repeat(32)
    )
}

// Property: row 0 counts a copy of the served log with no sighting for its relay as missing, and a sighting of a
// pair that no step served as extra, and nothing when the record holds exactly the served pairs; a served URL that
// is no relay of the registry is missing, never dropped. Source of truth: the rows planted and deleted by hand in the
// tables of the migration.
#[test]
fn row0_finds_a_missing_copy() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    db.table("relays");
    db.table("sessions");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relays (id, url, network, host, norm_version, secret_path, discovered_at, \
         discovered_source) VALUES (1, 'ws://r0.replay.test:4000', 'clearnet', 1, 1, 0, now64(3), 'config'), \
         (2, 'ws://r1.replay.test:4000', 'clearnet', 1, 1, 0, now64(3), 'config')"
    ))
    .unwrap();
    let names = [
        (
            "ws://127.0.2.1:4000".to_owned(),
            "ws://r0.replay.test:4000".to_owned(),
        ),
        // Another address on the same port: the map holds the address, not only the port.
        (
            "ws://127.0.2.2:4000".to_owned(),
            "ws://r1.replay.test:4000".to_owned(),
        ),
    ];
    row0::map_relays(
        ch,
        &format!("(SELECT id, url FROM {name}.relays FINAL)"),
        name,
        &names,
    )
    .unwrap();
    // Step 1 served id 01 on both relays (live), id 02 on relay 2 (req).
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let log = format!(
        "ws://127.0.2.1:4000\t{a}\tlive\t{t}\nws://127.0.2.2:4000\t{a}\tlive\t{t}\nws://127.0.2.2:4000\t{b}\treq\t{t}\n",
        a = id(1),
        b = id(2),
        t = T0 + 10
    );
    row0::load(ch, name, 1, log.as_bytes()).unwrap();
    for (relay, i, method) in [(1, 1, "live"), (2, 1, "live"), (2, 2, "req")] {
        ch.query(&sighting(name, relay, i, method, T0 + 20))
            .unwrap();
    }
    let check = || row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
    let whole = check();
    assert_eq!((whole.missing, whole.extra), (0, 0));
    assert_eq!(row0::summary(&[whole]), "0 missing · 0 extra over 1 step");

    // A sighting deleted by hand after the step.
    ch.query(&format!(
        "ALTER TABLE {name}.sightings DELETE WHERE relay = 2 AND id = unhex('{}') SETTINGS mutations_sync = 2",
        id(2)
    ))
    .unwrap();
    let lost = check();
    assert_eq!((lost.missing, lost.extra), (1, 0));
    assert_eq!(row0::summary(&[lost]), "1 missing · 0 extra over 1 step");

    // A planted sighting of a pair never served: id 01 on relay 1 by req is served (as live), id 03 is not.
    ch.query(&sighting(name, 1, 1, "req", T0 + 30)).unwrap();
    ch.query(&sighting(name, 1, 3, "live", T0 + 30)).unwrap();
    let planted = check();
    assert_eq!((planted.missing, planted.extra), (1, 1));
    assert_eq!(row0::summary(&[planted]), "1 missing · 1 extra over 1 step");
    // Outside the window of the step it is no extra of that step.
    assert_eq!(
        row0::check(ch, name, name, 1, T0 + 31, T0 + 60_000)
            .unwrap()
            .extra,
        0
    );

    // A copy served under a URL that no relay of the registry has.
    row0::load(
        ch,
        name,
        2,
        format!("ws://127.0.2.3:4000\t{}\tlive\t{}\n", id(4), T0).as_bytes(),
    )
    .unwrap();
    let unknown = row0::check(ch, name, name, 2, T0 + 60_000, T0 + 120_000).unwrap();
    assert_eq!((unknown.missing, unknown.extra), (1, 0));

    // Row 0 during row 3 counts the copies (`row0::COPIES`): not the `neg` lines (an announced id is no copy) nor the
    // `probe` line (collect writes no copy of it), but the `req` copy of an announced pair: relay 1 announced id 05
    // and id 06, served id 06 by `req` and id 07 to the probe, none sighted.
    row0::load(
        ch,
        name,
        3,
        format!(
            "ws://127.0.2.1:4000\t{a}\tneg\t{t}\nws://127.0.2.1:4000\t{b}\tneg\t{t}\nws://127.0.2.1:4000\t{b}\treq\t{t}\nws://127.0.2.1:4000\t{c}\tprobe\t{t}\n",
            a = id(5),
            b = id(6),
            c = id(7),
            t = T0
        )
        .as_bytes(),
    )
    .unwrap();
    let at3 = |keep: &str| {
        row0::check_where(ch, name, name, 3, T0 + 60_000, T0 + 120_000, keep)
            .unwrap()
            .missing
    };
    assert_eq!(
        (at3("1"), at3("method != 'neg'"), at3(row0::COPIES)),
        (3, 2, 1)
    );

    // Hostile repeats: a lost pair served twice in a step (live, then req) is one missing pair; an extra pair with a
    // row per method is one extra pair (relay 2 id 08); the joins hold every repeat, DISTINCT runs on their output.
    row0::load(
        ch,
        name,
        4,
        format!(
            "ws://127.0.2.2:4000\t{a}\tlive\t{t}\nws://127.0.2.2:4000\t{a}\treq\t{t}\n",
            a = id(9),
            t = T0 + 130_000
        )
        .as_bytes(),
    )
    .unwrap();
    for method in ["live", "req"] {
        ch.query(&sighting(name, 2, 8, method, T0 + 130_000))
            .unwrap();
    }
    let repeats = row0::check(ch, name, name, 4, T0 + 120_000, T0 + 180_000).unwrap();
    assert_eq!((repeats.missing, repeats.extra), (1, 1));

    // With a join bound of 1,000 bytes each join of a step goes to disk in buckets (a phase of the read load passes
    // 1 GB, #2023): every step gives the same counts as in memory.
    for (step, from, to) in [
        (1, T0, T0 + 60_000),
        (1, T0 + 31, T0 + 60_000),
        (2, T0 + 60_000, T0 + 120_000),
        (3, T0, T0 + 60_000),
        (4, T0 + 120_000, T0 + 180_000),
    ] {
        let whole = row0::check(ch, name, name, step, from, to).unwrap();
        let spilled =
            row0::check_bounded(ch, name, name, step, from, to, "1", joins_of(ch, 1_000)).unwrap();
        assert_eq!(spilled, whole, "step {step}");
    }
}

// Property: a join of row 0 that needs more buckets than its bound allows fails the check; no count comes from a join
// past its bound. 3,000 served lines and 1,500 sightings need more than 16 buckets of 1 byte. A bucket holds 4 MiB, and
// the data of the other tests lowers the memory of the server, so 1,024 buckets reach the memory bound of the query
// first on some hosts; 16 take 60 MiB. Source of truth: the grace hash join's own limit, `LIMIT_EXCEEDED` (290), read
// from the error text, and the 1,500 lines planted with no sighting.
#[test]
fn row0_fails_past_its_join_bound() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    let log: String = (0..3_000u16)
        .map(|n| format!("ws://127.0.2.1:4000\t{}\tlive\t{}\n", neg_id(n), T0 + 10))
        .collect();
    row0::load(ch, name, 1, log.as_bytes()).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT 1700000000, unhex(repeat(leftPad(lower(hex(number)), 4, '0'), 16)), 0, 'live', 0, \
         fromUnixTimestamp64Milli({}), 1, 1 FROM numbers(1500)",
        T0 + 20
    ))
    .unwrap();
    let past = row0::Bound {
        buckets: 16,
        ..joins_of(ch, 1)
    };
    let err = row0::check_bounded(ch, name, name, 1, T0, T0 + 60_000, "1", past).unwrap_err();
    assert!(err.to_string().contains("Code: 290."), "{err}");
    let c = row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
    assert_eq!((c.missing, c.extra), (1_500, 0));
}

// Property: the bounds of row 0 follow the memory of the server (#2025): a query takes at most half of it, a join a
// third of the query and at most `JOIN_BYTES`, and neither bound is ever 0, which ClickHouse reads as no limit; a
// server memory that is no number of bytes above 0 is an error, never a query with no bound. Source of truth: the
// rule computed by hand, the 2.83 GiB of the server of the small machine (the error of #2025) and
// `max_memory_usage` in the ClickHouse settings documentation ("0 means unlimited").
#[test]
fn row0_bound_follows_the_server_memory() {
    let small = row0::Bound::of(3_038_000_000);
    assert_eq!((small.query, small.join), (1_519_000_000, 506_333_333));
    assert_eq!(row0::Bound::of(9_588_433_305).join, row0::JOIN_BYTES);
    let least = |server| {
        let of = row0::Bound::of(server);
        (of.query, of.join, of.buckets)
    };
    assert_eq!((least(1), least(5)), ((1, 1, 1_024), (2, 1, 1_024)));
    assert_eq!(row0::bound_of("3038000000\n").unwrap(), small);
    for hostile in [
        "0",
        "",
        "\\N",
        "-1",
        "2.83e9",
        "18446744073709551616",
        "3038000000 1",
    ] {
        let err = row0::bound_of(hostile).unwrap_err().to_string();
        assert!(
            err.contains("max_server_memory_usage"),
            "{hostile:?}: {err}"
        );
    }
}

/// A bound with numbers that no server gives.
const PLANTED: row0::Bound = row0::Bound {
    query: 700_000_001,
    join: 200_000_003,
    buckets: row0::JOIN_BUCKETS,
};

// Property: each query of row 0 after a step carries the bound that it is given (`held_without_sighting_is_missing`
// checks the queries over held history), and with none given both carry the one that the rule makes of one reading of
// the server: no query of row 0 runs with no memory limit (#2025: a query asked 2.90 GiB of a server of 2.83 GiB).
// Source of truth: the numbers planted here, the rule of `row0_bound_follows_the_server_memory` and the settings of
// each query in `system.query_log`; for the reading of the server, the memory that it runs in, of its container or of the
// host when the container has no limit (`CGroupMemoryTotal` is 0 then): ClickHouse moves the limit while it runs, so a
// reading of the test can be another one than that of the check, and never above that memory.
#[test]
fn row0_queries_carry_their_bound() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.1:4000', 1)"
    ))
    .unwrap();
    let log = format!(
        "ws://127.0.2.1:4000\t{}\tlive\t{}\n",
        "01".repeat(32),
        T0 + 10
    );
    row0::load(ch, name, 1, log.as_bytes()).unwrap();
    let c = row0::check_bounded(ch, name, name, 1, T0, T0 + 60_000, "1", PLANTED).unwrap();
    assert_eq!((c.missing, c.extra), (1, 0));
    let planted = (PLANTED.query, PLANTED.join, "grace_hash".to_owned());
    assert_eq!(row0_settings(ch, name, 2), vec![planted; 2]);
    let c = row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
    assert_eq!((c.missing, c.extra), (1, 0));
    let rows = row0_settings(ch, name, 4);
    let query = rows[2].0;
    let whole = "SELECT toUInt64(min(value)) FROM system.asynchronous_metrics \
                 WHERE metric IN ('CGroupMemoryTotal', 'OSMemoryTotal') AND value > 0";
    let whole: u64 = ch.query(whole).unwrap().trim().parse().unwrap();
    assert!(
        query > 0 && query <= whole / 2,
        "a server in {whole} bytes: {rows:?}"
    );
    let ruled = (query, (query / 3).min(1_000_000_000), "grace_hash".into());
    assert_eq!(rows[2..], [ruled.clone(), ruled], "missing and extra");
}

/// The settings of the queries of row 0 in the database `name` (its joins: `ANTI JOIN`) in the order of their start, each
/// as `max_memory_usage`, `max_bytes_in_join` and `join_algorithm`, once there are `n`. ClickHouse answers a query before
/// it writes its `QueryFinish` row: the flush and the read run again until there are `n` rows, at most 100 times, never on
/// a clock.
fn row0_settings(ch: &Ch, name: &str, n: usize) -> Vec<(u64, u64, String)> {
    let mut rows = Vec::new();
    for _ in 0..100 {
        ch.query("SYSTEM FLUSH LOGS").unwrap();
        rows = ch
            .query(&format!(
                "SELECT Settings['max_memory_usage'], Settings['max_bytes_in_join'], Settings['join_algorithm'] \
                 FROM system.query_log WHERE type = 'QueryFinish' AND has(databases, '{name}') \
                 AND position(query, 'ANTI JOIN') > 0 AND position(query, 'system.query_log') = 0 \
                 ORDER BY query_start_time_microseconds FORMAT TSV"
            ))
            .unwrap()
            .lines()
            .map(|row| {
                let [query, join, algorithm] = row.split('\t').collect::<Vec<_>>()[..] else {
                    panic!("{row}")
                };
                let bytes = |of: &str| of.parse().unwrap();
                (bytes(query), bytes(join), algorithm.to_owned())
            })
            .collect();
        if rows.len() >= n {
            break;
        }
    }
    rows
}

// Property: a query of row 0 past its memory bound fails the check with the error of ClickHouse and names the step,
// the count and the bound; no count comes from a query that stopped. 200,000 served lines and their sightings need
// more than 4 MiB in the join of `missing`. Source of truth: `MEMORY_LIMIT_EXCEEDED` (241) of ClickHouse, read from
// the error text, and the pairs planted by hand: every served pair sighted but one.
#[test]
fn row0_fails_past_its_query_bound() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_map SELECT concat('ws://127.0.2.1:', toString(10000 + number)), number + 1 \
         FROM numbers(10)"
    ))
    .unwrap();
    let pairs = "FROM (SELECT number AS e FROM numbers(20000)) ARRAY JOIN range(10) AS j";
    ch.query(&format!(
        "INSERT INTO {name}.served SELECT concat('ws://127.0.2.1:', toString(10000 + j)), SHA256(toString(e)), \
         'live', {T0} + e % 60000, 1 {pairs}"
    ))
    .unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT 1700000000 + e % 1000, SHA256(toString(e)), 1 + j, 'live', 0, \
         fromUnixTimestamp64Milli(toInt64({T0} + e % 60000 + 5)), 1, 1 {pairs} WHERE e > 0 OR j > 0"
    ))
    .unwrap();
    let small = row0::Bound {
        query: 4 << 20,
        join: row0::JOIN_BYTES,
        buckets: row0::JOIN_BUCKETS,
    };
    let err = row0::check_bounded(ch, name, name, 1, T0, T0 + 60_000, "1", small)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Code: 241.") && err.contains(&format!("row 0 of step 1, missing, {small:?}")),
        "{err}"
    );
    let c = row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
    assert_eq!((c.missing, c.extra, c.unserved), (1, 0, 0));
}

// Property: rows that a writer inserts while row 0 counts change no count of the pairs they do not touch: sightings
// of another relay, first seen after the window, written in a loop during 20 counts (half of them with the joins on
// disk), leave each count at 1 missing and 0 extra. Source of truth: the served lines and the sighting planted by
// hand; the writer's rows are of no served pair and outside the window.
#[test]
fn row0_counts_beside_a_writer() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.1:4000', 1)"
    ))
    .unwrap();
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let log = format!(
        "ws://127.0.2.1:4000\t{}\tlive\t{t}\nws://127.0.2.1:4000\t{}\tlive\t{t}\n",
        id(1),
        id(2),
        t = T0 + 10
    );
    row0::load(ch, name, 1, log.as_bytes()).unwrap();
    ch.query(&sighting(name, 1, 1, "live", T0 + 20)).unwrap();
    let stop = AtomicBool::new(false);
    let written = std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut n: u32 = 0;
            // At most 40 rows: the bound of 1,000 bytes holds them in fewer than 1,024 buckets.
            while !stop.load(Ordering::Relaxed) && n < 40 {
                let b = u8::try_from(3 + n).unwrap();
                ch.query(&sighting(name, 2, b, "live", T0 + 120_000))
                    .unwrap();
                n += 1;
            }
            n
        });
        for k in 0..20 {
            let join = if k % 2 == 0 { row0::JOIN_BYTES } else { 1_000 };
            let c =
                row0::check_bounded(ch, name, name, 1, T0, T0 + 60_000, "1", joins_of(ch, join))
                    .unwrap();
            assert_eq!((c.missing, c.extra, c.unserved), (1, 0, 0), "count {k}");
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap()
    });
    assert!(written > 0, "the writer wrote while row 0 counted");
}

/// One `neg` session of relay 1 over `[T0, T0 + 20 ms]`, planted with `status`, `missing` and `unserved`, and the
/// served log of step 1: relay 1 announces each id of `lacking` at `at` and serves no body of it; it announces and
/// serves id 1, which has its sighting; it announces and serves each id of `bodied`, which has none. Returns row 0 of
/// step 1.
struct NegCase {
    status: &'static str,
    t_from: u64,
    missing: u64,
    unserved: Vec<u16>,
    lacking: Vec<u16>,
    at: u64,
    bodied: Vec<u16>,
}

fn neg_id(n: u16) -> String {
    format!("{n:04x}").repeat(16)
}

impl NegCase {
    fn new(missing: u64, unserved: &[u16], lacking: &[u16]) -> NegCase {
        NegCase {
            status: "ok",
            t_from: 1_690_000_000,
            missing,
            unserved: unserved.to_vec(),
            lacking: lacking.to_vec(),
            at: T0 + 10,
            bodied: Vec::new(),
        }
    }

    fn row0(&self) -> row0::Completeness {
        let db = TempCh::new();
        let (ch, name) = (&db.ch, db.name.as_str());
        db.table("sightings");
        db.table("sessions");
        row0::create(ch, name).unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.1:4000', 1)"
        ))
        .unwrap();
        let line = |n: u16, method: &str, ms: u64| {
            format!("ws://127.0.2.1:4000\t{}\t{method}\t{ms}\n", neg_id(n))
        };
        let mut log = line(1, "neg", T0 + 5) + &line(1, "req", T0 + 6);
        for &n in &self.lacking {
            log += &line(n, "neg", self.at);
        }
        for &n in &self.bodied {
            log += &line(n, "neg", T0 + 5);
            log += &line(n, "req", T0 + 6);
        }
        row0::load(ch, name, 1, log.as_bytes()).unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             VALUES (1700000000, unhex('{}'), 1, 'req', 0, fromUnixTimestamp64Milli({}), 1, 1)",
            neg_id(1),
            T0 + 7
        ))
        .unwrap();
        let unserved: Vec<String> = self
            .unserved
            .iter()
            .map(|&n| format!("unhex('{}')", neg_id(n)))
            .collect();
        ch.query(&format!(
            "INSERT INTO {name}.sessions (id, relay, method, status, t_from, t_to, started, ended, missing, unserved) \
             SELECT 7, 1, 'neg', '{}', {}, 1700000001, fromUnixTimestamp64Milli({T0}), \
             fromUnixTimestamp64Milli({}), {}, CAST([{}], 'Array(FixedString(32))')",
            self.status,
            self.t_from,
            T0 + 20,
            self.missing,
            unserved.join(", ")
        ))
        .unwrap();
        let c = row0::check(ch, name, name, 1, T0, T0 + 60_000).unwrap();
        // The exemption with its joins on disk judges the same.
        let spilled =
            row0::check_bounded(ch, name, name, 1, T0, T0 + 60_000, "1", joins_of(ch, 1_000))
                .unwrap();
        assert_eq!(spilled, c);
        c
    }
}

// Property: an id that relay R announced in the window of an `ok` `neg` session and never served, with no sighting on
// R, is no missing copy when the session counted it unserved (`missing` 1, the id in `unserved`): row 0 prints it as
// unserved. Source of truth: the session row and the served lines planted by hand, read against
// docs/spec/collect.md#nip77, "Unserved ids".
#[test]
fn row0_exempts_unserved() {
    let c = NegCase::new(1, &[0xE], &[0xE]).row0();
    assert_eq!((c.missing, c.extra, c.unserved), (0, 0, 1));
    assert_eq!(
        row0::summary(&[c]),
        "0 missing · 0 extra · 1 unserved over 1 step"
    );
}

// Property: the exemption takes out only what the session row vouches for. An id it does not list, a session that
// counts none, a second id beyond its count, an id announced outside its window, an id whose body was served and not
// recorded, and a session that did not end `ok` each leave the id missing; above the list limit (100) every id
// without a sighting is exempt while they are at most its `missing`, and none is when they are more. Source of truth:
// the session rows and served lines planted by hand, read against docs/spec/collect.md#nip77 and
// docs/spec/data.md#sessions (the limit of `unserved`).
#[test]
fn row0_unserved_hostile() {
    let missing = |c: row0::Completeness| (c.missing, c.unserved);
    // The id in the log is E, the list names F.
    assert_eq!(missing(NegCase::new(1, &[0xF], &[0xE]).row0()), (1, 0));
    // The session counted no unserved id.
    assert_eq!(missing(NegCase::new(0, &[0xE], &[0xE]).row0()), (1, 0));
    // Two ids lack a sighting, the session counted one: E is vouched for, G is lost.
    assert_eq!(missing(NegCase::new(1, &[0xE], &[0xE, 0x6]).row0()), (1, 1));
    // E announced after the session ended: no session vouches for it.
    let late = NegCase {
        at: T0 + 30,
        ..NegCase::new(1, &[0xE], &[0xE])
    };
    assert_eq!(missing(late.row0()), (1, 0));
    // A body of E was served and not recorded: a lost copy, whatever the session counts.
    let bodied = NegCase {
        bodied: vec![0xE],
        ..NegCase::new(1, &[0xE], &[])
    };
    assert_eq!(missing(bodied.row0()), (1, 0));
    // Above the limit of the list: 150 counted, the first 100 listed, 102 without a sighting.
    let listed: Vec<u16> = (0x100..0x164).collect();
    let mut lacking = listed.clone();
    lacking.extend([0x200, 0x201]);
    assert_eq!(
        missing(NegCase::new(150, &listed, &lacking).row0()),
        (0, 102)
    );
    // ... and 101 counted for those 102: the count does not vouch for them, all are missing.
    assert_eq!(
        missing(NegCase::new(101, &listed, &lacking).row0()),
        (102, 0)
    );
}

// Property: the `unserved` list of a `neg` session exempts only when the session covers its window: it ended `ok`, or
// its visit ended (`no_credit`) after a stretch that it covers. One with any other status, or with no piece finished,
// exempts nothing. Source of truth: the session row planted by hand, read against
// docs/spec/data.md#sessions (the status table).
#[test]
fn row0_unserved_needs_an_ok_session() {
    let of = |status, t_from| {
        let c = NegCase {
            status,
            t_from,
            ..NegCase::new(1, &[0xE], &[0xE])
        }
        .row0();
        (c.missing, c.unserved)
    };
    assert_eq!(of("interrupted", 1_690_000_000), (1, 0));
    assert_eq!(of("no_credit", 1_690_000_000), (0, 1));
    assert_eq!(of("no_credit", 1_700_000_001), (1, 0));
}

// Property: a copy that was served before the step quiesced and is recorded only after the first count (it waited in
// the socket buffers of a relay whose reads collect paused) is late, not missing: row 0 counts again after each newer
// epoch and ends at 0; a copy that never arrives is still missing when the wait for an epoch ends at its limit.
// Source of truth: the served line and the sighting planted by hand, the second one only at the first newer epoch.
#[test]
fn row0_counts_a_late_copy_again() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    row0::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.1:4000', 1)"
    ))
    .unwrap();
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let line = |step: u32, b: u8| {
        let log = format!("ws://127.0.2.1:4000\t{}\tlive\t{}\n", id(b), T0 + 10);
        row0::load(ch, name, step, log.as_bytes()).unwrap();
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let count =
        |step: u32| move || row0::check(ch, name, name, step, T0, T0 + 60_000).map(|c| (c, ()));

    // Step 1: the copy arrives at the first newer epoch.
    line(1, 1);
    let (mut epochs, mut first) = (0, None);
    let (late, (), quiesced) = rt
        .block_on(row0::recount(
            true,
            || {
                let c = count(1)()?;
                first.get_or_insert(c.0.missing);
                Ok(c)
            },
            async || {
                epochs += 1;
                ch.query(&sighting(name, 1, 1, "live", T0 + 20_000))
                    .unwrap();
                true
            },
        ))
        .unwrap();
    assert_eq!(
        first,
        Some(1),
        "the first count runs before the copy is recorded"
    );
    assert_eq!(
        (late.missing, late.extra, quiesced, epochs),
        (0, 0, true, 1)
    );

    // Step 2: the copy never arrives; the third wait ends at its limit.
    line(2, 2);
    let mut waits = 0;
    let (lost, (), quiesced) = rt
        .block_on(row0::recount(true, count(2), async || {
            waits += 1;
            waits < 3
        }))
        .unwrap();
    assert_eq!((lost.missing, quiesced, waits), (1, false, 3));

    // A step that did not quiesce keeps its first count and waits for no epoch.
    let (once, (), _) = rt
        .block_on(row0::recount(false, count(2), async || panic!("no wait")))
        .unwrap();
    assert_eq!(once.missing, 1);
}

/// A container of its own, removed at the end with its anonymous volumes: the engine images declare a `VOLUME`
/// (docs/spec/code.md#own-engine).
struct TempContainer(String);

impl Drop for TempContainer {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", "-v", &self.0])
            .output();
    }
}

/// The names of the volumes that the container `id` mounts.
fn volumes(id: &str) -> Vec<String> {
    let names = docker(&[
        "inspect",
        "-f",
        "{{range .Mounts}}{{if eq .Type \"volume\"}}{{.Name}} {{end}}{{end}}",
        id,
    ]);
    names.split_whitespace().map(str::to_owned).collect()
}

/// Whether Docker has the volume `name`.
fn volume_exists(name: &str) -> bool {
    std::process::Command::new("docker")
        .args(["volume", "inspect", name])
        .output()
        .unwrap()
        .status
        .success()
}

// Property: a container of a test leaves no volume: the anonymous volume of the `VOLUME` of the PostgreSQL 18 image
// goes with the container when its `TempContainer` is dropped. Source of truth: `docker volume inspect` of the volume
// that `docker inspect` names in the mounts of the container.
#[test]
fn a_temp_container_leaves_no_volume() {
    let container = limited_container(&[], RUNS_ON);
    let mounted = volumes(&container.0);
    assert_eq!(mounted.len(), 1, "{mounted:?}");
    assert!(volume_exists(&mounted[0]));
    drop(container);
    assert!(!volume_exists(&mounted[0]), "{} is left", mounted[0]);
}

fn docker(args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `oom_kill` of /proc/vmstat: the processes the kernel's OOM killer ended since boot, in every cgroup of the host.
fn host_oom_kills() -> u64 {
    let vmstat = std::fs::read_to_string("/proc/vmstat").unwrap();
    vmstat
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill ")?.parse().ok())
        .unwrap()
}

/// The `die` and `start` events of a container from now on, as a live stream. A test makes it before the step whose
/// event it waits for, so the event cannot come before the wait: `docker wait` after an exit that a restart policy
/// follows waits for the next stop, which may never come (#1635). The `--until` of 120 s is the hang guard: the
/// stream then ends and `next` fails. Drop ends the client.
struct Events {
    id: String,
    child: std::process::Child,
    lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
}

impl Events {
    fn follow(id: &str) -> Events {
        let since = now_ms();
        let at = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
        let mut child = std::process::Command::new("docker")
            .args([
                "events",
                "--since",
                &at(since),
                "--until",
                &at(since + 120_000),
            ])
            .args(["--filter", &format!("container={id}")])
            .args(["--filter", "event=die", "--filter", "event=start"])
            .args(["--format", "{{.Action}} {{.Actor.Attributes.exitCode}}"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        Events {
            id: id.to_owned(),
            child,
            lines: std::io::BufRead::lines(std::io::BufReader::new(out)),
        }
    }

    /// Waits for the next event `action` and skips the others; for `die`, the exit status of the main process.
    fn next(&mut self, action: &str) -> String {
        for line in self.lines.by_ref().map_while(Result::ok) {
            let (name, code) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            if name == action {
                return code.trim().to_owned();
            }
        }
        panic!("no {action} of {} within 120 s", self.id);
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A folder of the test that a container sees as `/shared`, removed at the end. The file `go` in it lets a main
/// process that ends itself go on. The test writes it on the host, not through `docker exec`: the end of the main
/// process kills every other process of the container, so an exec that has just written the file can still fail, with
/// 137 and no message.
struct Shared(std::path::PathBuf);

impl Shared {
    fn new() -> Shared {
        let dir = std::env::temp_dir().join(fresh_name());
        std::fs::create_dir(&dir).unwrap();
        Shared(dir)
    }

    /// The value of `docker run --mount`.
    fn mount(&self) -> String {
        format!("type=bind,src={},dst=/shared,readonly", self.0.display())
    }

    fn go(&self) {
        std::fs::write(self.0.join("go"), b"").unwrap();
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A container of the PostgreSQL 18 image of compose.yaml with a memory limit of 32 MiB and no swap, that runs
/// `script` in `sh`, with the `options` of `docker run`. With none of them it has no restart policy, as in
/// tests/load/compose.yaml.
fn limited_container(options: &[&str], script: &str) -> TempContainer {
    let name = fresh_name();
    let run = ["run", "-d", "--name", &name];
    let limits = ["--memory", "32m", "--memory-swap", "32m"];
    let main = ["--entrypoint", "sh", "postgres:18", "-c", script];
    TempContainer(docker(&[&run, options, &limits, &main].concat()))
}

/// The restart policy of a container that Docker starts again after a failure.
const RESTARTS: [&str; 2] = ["--restart", "on-failure"];

// Property: a service whose main process the OOM killer ends during a step keeps its Id and start time and loses
// its cgroup; it still counts as a memory error, also when Docker does not report OOMKilled, and also when it is
// started again after the kill; the same container running and unchanged does not count. Docker sets OOMKilled from
// an OOM event of containerd that is not ordered with the exit: the `die` event can come before it, and containerd
// 2.2 and older can drop it when the cgroup is empty before its watcher reads memory.events (#1440). Source of truth:
// the kernel, by the exit status 137 (SIGKILL, which nothing else sends to this container) and a rise of oom_kill of
// /proc/vmstat across the step; a real container whose process reads /dev/zero as one line under 32 MiB.
#[test]
fn an_oom_killed_service_is_a_memory_error() {
    // The process waits for the file /shared/go, then holds a line of /dev/zero that never ends.
    let shared = Shared::new();
    let container = limited_container(
        &["--mount", &shared.mount()],
        "while [ ! -e /shared/go ]; do sleep 0.05; done; exec tail /dev/zero",
    );
    let id = container.0.as_str();
    let start = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (start.status.as_str(), start.oom_killed),
        ("running", false)
    );
    assert!(
        stack::memory_errors(
            std::slice::from_ref(&start),
            std::slice::from_ref(&start),
            &[]
        )
        .is_empty()
    );

    // The step: the process takes memory until the kernel kills it; its `die` event says it has ended.
    let kills = host_oom_kills();
    let mut events = Events::follow(id);
    shared.go();
    let code = events.next("die");
    let end = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (code.as_str(), host_oom_kills() > kills),
        ("137", true),
        "the kernel's OOM killer ended the process: {end:?}"
    );
    assert_eq!(
        (
            end.id.as_str(),
            end.started_at.as_str(),
            end.status.as_str()
        ),
        (start.id.as_str(), start.started_at.as_str(), "exited"),
        "the same container, not started again"
    );
    let not_reported = Container {
        oom_killed: false,
        ..end.clone()
    };
    assert_eq!(
        stack::memory_errors(std::slice::from_ref(&start), &[not_reported], &[]),
        vec!["collect"]
    );
    assert_eq!(
        stack::memory_errors(std::slice::from_ref(&start), &[end], &[]),
        vec!["collect"]
    );

    // Started again after the kill (#1368): the same Id and a new start, which waits for the file as the first did.
    // Its OOMKilled is not read: Docker clears it on the start, and a late OOM event of the kill can set it again.
    std::fs::remove_file(shared.0.join("go")).unwrap();
    docker(&["start", id]);
    let again = stack::inspect("collect", id).unwrap();
    assert_eq!(again.id, start.id);
    assert_ne!(again.started_at, start.started_at);
    assert_eq!(
        stack::memory_errors(&[start], &[again], &[]),
        vec!["collect"]
    );
}

// Property: a process that ends on its own with status 137 is no OOM kill: Docker does not report OOMKilled for it.
// It is still a stopped service, so it counts as a memory error: the state of a stopped container cannot tell a
// self exit from an OOM kill whose event Docker missed (above), and the row fails rather than pass on a lost kill.
// Source of truth: a real container whose process exits with 137 and never nears its 32 MiB.
#[test]
fn a_self_exit_with_137_is_no_oom_kill_and_still_a_stop() {
    let shared = Shared::new();
    let container = limited_container(
        &["--mount", &shared.mount()],
        "while [ ! -e /shared/go ]; do sleep 0.05; done; exit 137",
    );
    let id = container.0.as_str();
    let start = stack::inspect("collect", id).unwrap();
    let mut events = Events::follow(id);
    shared.go();
    assert_eq!(events.next("die"), "137");
    let end = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (end.status.as_str(), end.oom_killed, end.started_at.as_str()),
        ("exited", false, start.started_at.as_str())
    );
    assert_eq!(stack::memory_errors(&[start], &[end], &[]), vec!["collect"]);
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn probe(oom_kill: Option<u64>, started_at: &str, status: &str) -> oom::Probe {
    oom::Probe {
        oom_kill,
        state: Some(oom::State {
            started_at: started_at.into(),
            status: status.into(),
        }),
    }
}

fn end(first: oom::Probe, again: Option<u64>) -> oom::End {
    oom::End {
        probe: first,
        again,
    }
}

// Property: the count of docs/spec/code.md#load-report counts each OOM kill once: a main kill that a policy start
// follows is 1 whether a sample read the killed cgroup's oom_kill 1 or not; a kill in the last seconds that only the
// sample of ended_ms sees (no cgroup, or the state `restarting`) is 1; a failed cgroup read at ended_ms whose state
// names a new running start is the gap before that start, and only the second read decides for it; a child kill and
// then a main kill in one start are 2 by the stream; a start that a step made ends no start as a kill. Source of
// truth: the samples written here, in the order that Docker 29.10.1 gives them (#1368, PR #1369).
#[test]
fn oom_kill_counts_one_kill_once() {
    let (s1, s2, s3) = (
        "2026-12-15T00:00:00.1Z",
        "2026-12-15T00:05:00.2Z",
        "2026-12-15T00:09:00.3Z",
    );
    let running = |at| end(probe(Some(0), at, "running"), Some(0));
    // A container that runs on.
    let on = [probe(Some(0), s1, "running"), probe(Some(0), s1, "running")];
    assert_eq!(oom::count(&on, &running(s1), &[], 0), 0);
    // A main kill and a policy start: without and with a sample of the killed cgroup's oom_kill 1, the gap, then the
    // new start's cgroup of 0; with and without its event on the stream.
    let unseen = [
        probe(Some(0), s1, "running"),
        probe(None, s1, "restarting"),
        probe(Some(0), s2, "running"),
    ];
    let seen = [
        probe(Some(0), s1, "running"),
        probe(Some(1), s1, "running"),
        probe(None, s2, "running"),
        probe(Some(0), s2, "running"),
    ];
    for probes in [&unseen[..], &seen[..]] {
        for events in [0, 1] {
            assert_eq!(oom::count(probes, &running(s2), &[], events), 1);
        }
    }
    // The kill in the last seconds: no event, no next start, and at ended_ms no cgroup or the state `restarting`.
    assert_eq!(
        oom::count(&on, &end(probe(None, s1, "running"), None), &[], 0),
        1
    );
    assert_eq!(
        oom::count(&on, &end(probe(Some(0), s1, "restarting"), Some(0)), &[], 0),
        1
    );
    assert_eq!(
        oom::count(&on, &end(probe(None, s1, "exited"), None), &[], 0),
        1
    );
    // At ended_ms no cgroup, then a new policy start `running`: the second read of 0 is the new start, running on;
    // a second read that fails is a kill of the new start too.
    let gap = probe(None, s2, "running");
    assert_eq!(oom::count(&on, &end(gap.clone(), Some(0)), &[], 0), 1);
    assert_eq!(oom::count(&on, &end(gap.clone(), None), &[], 0), 2);
    // A failed read of a start that a sample before named needs no second read: its cgroup is gone.
    assert_eq!(
        oom::count(&unseen, &end(probe(None, s2, "running"), Some(0)), &[], 0),
        2
    );
    // A child kill, then a main kill in one start: both on the stream; the cgroup read the first one only.
    let child = [probe(Some(0), s1, "running"), probe(Some(1), s1, "running")];
    assert_eq!(oom::count(&child, &running(s2), &[], 2), 2);
    assert_eq!(oom::count(&child, &running(s1), &[], 1), 1);
    // A start that a step made ends the start before it as no kill; a start after it that no step made does.
    let made = [
        probe(Some(0), s1, "running"),
        probe(Some(0), s2, "running"),
        probe(Some(0), s3, "running"),
    ];
    assert_eq!(oom::count(&made[..2], &running(s2), &[s2], 0), 0);
    assert_eq!(oom::count(&made, &running(s3), &[s2], 0), 1);
    assert_eq!(oom::count(&made, &running(s3), &[s2, s3], 0), 0);
    // A child kill before a made stop that only the stream saw.
    assert_eq!(oom::count(&made[..2], &running(s2), &[s2], 1), 1);
    // Docker does not answer at ended_ms: the last start counts as ended.
    let gone = end(
        oom::Probe {
            oom_kill: None,
            state: None,
        },
        None,
    );
    assert_eq!(oom::count(&on, &gone, &[], 0), 1);
}

/// The main process: on its first start it waits for /shared/go, then holds a line of /dev/zero that never ends;
/// on a later start it runs on until `TERM`.
const FIRST_START_ONLY: &str = "trap 'exit 0' TERM; if [ ! -e /first ]; then touch /first; \
    while [ ! -e /shared/go ]; do sleep 0.05; done; exec tail /dev/zero; fi; sleep 1000000 & wait";
/// A main process that runs on until `TERM`.
const RUNS_ON: &str = "trap 'exit 0' TERM; sleep 1000000 & wait";

// Property: a container whose main process the OOM killer ends on its first start, and that its restart policy
// starts again, gets oom_kill 1, both at once after the kill (no new start yet or a new one) and after the new start
// runs; so do a `docker restart` and a stop and start that no step made, which the count cannot tell from a kill;
// a container that runs on gets 0. Source of truth: the kernel, by the exit status 137 of the kill and a rise of
// oom_kill of /proc/vmstat across it; a real container with a restart policy under 32 MiB.
#[test]
fn oom_kill_counts_a_restarted_main_process() {
    let shared = Shared::new();
    let container = limited_container(
        &[&RESTARTS[..], &["--mount", &shared.mount()]].concat(),
        FIRST_START_ONLY,
    );
    let id = container.0.as_str();
    let since = now_ms();
    let at_once = oom::Watch::start("collect", id, since).unwrap();
    let later = oom::Watch::start("collect", id, since).unwrap();
    let kills = host_oom_kills();
    let mut events = Events::follow(id);
    shared.go();
    assert_eq!(events.next("die"), "137");
    assert!(host_oom_kills() > kills, "the kernel's OOM killer ended it");
    assert_eq!(at_once.end(now_ms(), &[]).unwrap(), 1);
    events.next("start");
    let state = stack::inspect("collect", id).unwrap();
    assert_eq!(state.status, "running");
    assert_eq!(later.end(now_ms(), &[]).unwrap(), 1);

    let runs_on = limited_container(&RESTARTS, RUNS_ON);
    let id = runs_on.0.as_str();
    let watch = oom::Watch::start("collect", id, now_ms()).unwrap();
    assert_eq!(watch.end(now_ms(), &[]).unwrap(), 0);
    let watch = oom::Watch::start("collect", id, now_ms()).unwrap();
    docker(&["restart", id]);
    assert_eq!(watch.end(now_ms(), &[]).unwrap(), 1);
    let watch = oom::Watch::start("collect", id, now_ms()).unwrap();
    docker(&["stop", id]);
    docker(&["start", id]);
    assert_eq!(watch.end(now_ms(), &[]).unwrap(), 1);
}

// Property: an OOM kill of a process that is not the main one gets oom_kill 1 with no new start: the cgroup reads it
// and the stream has its event. Source of truth: the kernel, by the exit status 137 of that process under 32 MiB
// and a rise of oom_kill of /proc/vmstat across it; the StartedAt of the container, unchanged.
#[test]
fn oom_kill_counts_a_child_kill() {
    let container = limited_container(&RESTARTS, RUNS_ON);
    let id = container.0.as_str();
    let start = stack::inspect("collect", id).unwrap();
    let watch = oom::Watch::start("collect", id, now_ms()).unwrap();
    let kills = host_oom_kills();
    let out = std::process::Command::new("docker")
        // `timeout` is the hang guard of a process that the limit does not end.
        .args(["exec", id, "timeout", "120", "tail", "/dev/zero"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(137));
    assert!(host_oom_kills() > kills, "the kernel's OOM killer ended it");
    let after = stack::inspect("collect", id).unwrap();
    assert_eq!(
        (after.started_at.as_str(), after.status.as_str()),
        (start.started_at.as_str(), "running")
    );
    assert_eq!(watch.end(now_ms(), &[]).unwrap(), 1);
}

// Property: a stop and a start of a container through `stack::stop_start`, the function of row 4, give oom_kill 0;
// the same stop and start outside it give 1. Source of truth: the StartedAt that the function records and the
// state of the container, running, after each.
#[test]
fn oom_kill_skips_a_start_the_harness_made() {
    let container = limited_container(&RESTARTS, RUNS_ON);
    let id = container.0.as_str();
    let watch = oom::Watch::start("clickhouse", id, now_ms()).unwrap();
    let made = stack::stop_start("clickhouse", id, Duration::ZERO).unwrap();
    assert_ne!(made.started_at, made.before.started_at);
    assert_eq!(stack::inspect("clickhouse", id).unwrap().status, "running");
    assert_eq!(watch.end(now_ms(), std::slice::from_ref(&made)).unwrap(), 0);
    // The start of another service is no start of this one.
    let other = stack::Restart {
        service: "collect",
        ..made.clone()
    };
    let watch = oom::Watch::start("clickhouse", id, now_ms()).unwrap();
    docker(&["stop", id]);
    docker(&["start", id]);
    assert_eq!(watch.end(now_ms(), &[made, other]).unwrap(), 1);
}

// Property: the bytes that the prune frees are those of the active parts of the months before its month: a month
// before it counts, its own month never, and a dropped month no more. Source of truth: `bytes_on_disk` of
// `system.parts`, summed per partition here.
#[test]
fn the_freed_bytes_are_the_months_before_the_prune() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    // In 2023-11, 2023-12 and 2024-01.
    for created_at in [1_700_000_000_u64, 1_702_600_000, 1_705_300_000] {
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {created_at}, unhex(lpad(hex(number), 64, '0')), 1, 'live', 0, now64(3), 1, 1 FROM numbers(1000)"
        ))
        .unwrap();
    }
    let part = |p: &str| -> u64 {
        ch.query(&format!(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = '{name}' AND partition_id = '{p}'"
        ))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
    };
    let (nov, dec) = (part("202311"), part("202312"));
    assert!(nov > 0 && dec > 0, "{nov} {dec}");
    assert_eq!(row7::month_bytes(ch, name, 202_312).unwrap(), nov);
    assert_eq!(row7::month_bytes(ch, name, 202_401).unwrap(), nov + dec);
    ch.query(&format!(
        "ALTER TABLE {name}.sightings DROP PARTITION ID '202311'"
    ))
    .unwrap();
    assert_eq!(row7::month_bytes(ch, name, 202_401).unwrap(), dec);
}

// Property: an insert that ClickHouse refuses because free disk is under `min_free_disk_bytes_to_perform_insert`
// counts as a rejected insert of row 7, and fails row 7 with that measure named alone, while every other measure of
// the row is at its pass value; the same row with no rejected insert passes; an insert of another database or of
// before the window counts not. Source of truth: the engine setting of a table of the migration raised above the
// free disk by hand, and the refusal (`NOT_ENOUGH_SPACE`) that ClickHouse answers to the insert.
#[test]
fn row7_fails_on_a_rejected_insert() {
    let db = TempCh::new();
    let other = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    other.table("sightings");
    // The clock of the server, which writes the times of `system.query_log`.
    let now = || -> u64 {
        ch.query("SELECT toUnixTimestamp64Milli(now64(3))")
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    // Before the window: a refusal that the count leaves out.
    let raise = |db: &str| {
        ch.query(&format!(
            "ALTER TABLE {db}.sightings MODIFY SETTING min_free_disk_bytes_to_perform_insert = 1000000000000000000"
        ))
        .unwrap();
    };
    raise(name);
    assert!(ch.query(&sighting(name, 1, 1, "live", T0)).is_err());
    // The window opens at the next millisecond of the server, after the refusal before it.
    let from = now() + 1;
    while now() < from {}
    let refused = ch.query(&sighting(name, 1, 2, "live", T0)).unwrap_err();
    assert!(
        refused.to_string().contains("NOT_ENOUGH_SPACE"),
        "{refused}"
    );
    raise(&other.name);
    assert!(ch.query(&sighting(&other.name, 1, 3, "live", T0)).is_err());
    let n = row7::rejected_inserts(ch, name, from).unwrap();
    assert_eq!(n, 1);

    let mut facts = row7::Facts {
        volume_bytes: row7::VOLUME_BYTES,
        judged: row7::Judged {
            history: Some((1, 4_900_000_000)),
            collection: Some((2, 3_900_000_000)),
            credit_zero_tick: Some(3),
            credit_zero_ticks: Some(1),
            live_lost_at_history: Some(0),
            live_held_at_guard: Some(0),
            live_before: 10,
        },
        inserts_rejected: n,
        prune_freed_bytes: 1,
        resume_s: 1.0,
        gaps_not_req: 0,
    };
    let row = ROWS.iter().find(|r| r.row == 7).unwrap();
    let judged = |f: &row7::Facts| {
        let m: Vec<Measure> = row7::measures(f)
            .into_iter()
            .map(|(name, v)| Measure::new(7, None, name, json!(v)))
            .collect();
        pass::judge(row, &m, None)
    };
    assert_eq!(
        judged(&facts),
        Verdict::Fail(vec!["inserts_rejected 1 against 0".to_owned()])
    );
    facts.inserts_rejected = 0;
    assert_eq!(judged(&facts), Verdict::Pass);
}

// Property: a live session that ended `interrupted` in the window returns as `req` only through a recovery of
// docs/spec/collect.md#live: a `req` session of the same relay that started at or after the end of the live
// session, with no `limit`, whose `since` and `until` hold that end. A gap with no `req`, with a page of history
// (`limit` 500), with a `req` that started before the gap, with a `req` from after the gap start or of another relay
// counts; a live session that ended `ok` or outside the window counts not. Source of truth: the session rows planted
// here.
#[test]
fn gaps_return_only_as_a_recovery() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sessions");
    let gap = T0;
    let s = gap / 1000;
    let req = |id: u64, relay: u32, started: u64, filter: String| {
        ch.query(&format!(
            "INSERT INTO {name}.sessions (id, relay, access, method, filter, started, ended, status) VALUES \
             ({id}, {relay}, 'anon', 'req', '{filter}', fromUnixTimestamp64Milli({started}), \
             fromUnixTimestamp64Milli({}), 'interrupted')",
            started + 100
        ))
        .unwrap();
    };
    for relay in 1..=7 {
        ch.query(&live_session(
            name,
            relay,
            u64::from(relay),
            gap - 60_000,
            gap,
            "interrupted",
        ))
        .unwrap();
    }
    ch.query(&live_session(name, 8, 8, gap - 60_000, gap, "ok"))
        .unwrap();
    ch.query(&live_session(
        name,
        9,
        9,
        gap - 600_000,
        gap - 300_000,
        "interrupted",
    ))
    .unwrap();
    let window = |since: u64, until: u64| format!("{{\"since\":{since},\"until\":{until}}}");
    // Relay 1: its recovery. Relay 2: none.
    req(101, 1, gap + 5_000, window(s - 120, s + 5));
    // Relay 3: a page of history over the gap.
    req(
        103,
        3,
        gap + 5_000,
        format!(
            "{{\"since\":{},\"until\":{},\"limit\":500}}",
            s - 120,
            s + 5
        ),
    );
    // Relay 4: a recovery that started before the gap.
    req(104, 4, gap - 10_000, window(s - 130, s - 10));
    // Relay 5: a later request that does not reach back to the gap start.
    req(105, 5, gap + 5_000, window(s + 1, s + 5));
    // Relay 6: the recovery of relay 7, not its own. Relay 7: its recovery.
    req(106, 7, gap + 5_000, window(s - 120, s + 5));
    assert_eq!(
        row7::gaps_not_req(ch, name, gap - 120_000, gap + 1).unwrap(),
        5
    );
    req(107, 6, gap + 6_000, window(s - 120, s + 6));
    req(108, 2, gap + 6_000, window(s - 120, s + 6));
    assert_eq!(
        row7::gaps_not_req(ch, name, gap - 120_000, gap + 1).unwrap(),
        3
    );
}

/// A live session row of `relay` with key `id`, written as collect writes its final row (ReplacingMergeTree by
/// `ended`: a later row of the same key with a later `ended` replaces it).
fn live_session(db: &str, relay: u32, id: u64, started: u64, ended: u64, status: &str) -> String {
    format!(
        "INSERT INTO {db}.sessions (id, relay, access, method, filter, started, ended, status) VALUES \
         ({id}, {relay}, 'anon', 'live', '{{\"limit\":0}}', fromUnixTimestamp64Milli({started}), \
         fromUnixTimestamp64Milli({ended}), '{status}')"
    )
}

// Property: row 4 counts each live session that ran when ClickHouse stopped and does not end where its socket
// stopped being read: sessions ended where reading stopped count not; one moved by hand past the resume instant
// counts and fails the row with that part named, and so does one still open; when every session ends at the instant
// reading resumed, each counts; a session that started after the resume, or ended before the stop, is not of the
// stop, and a relay with no session of the stop has nothing to judge. With no pause at all, every session that ran
// through the whole stop counts. Source of truth: the rows planted here, the instants of the stop, and the rise of
// the read-pause counter that the two sockets of relay 1 give when they stop at their `ended` and resume at R.
#[test]
fn row4_detects_a_late_session_end() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sessions");
    let stop = T0 + 180_000;
    let start = stop + 60_000;
    let r = start + 4_000;
    let pause = row4::Pause {
        resumed: r,
        rise_s: 62.0 + 34.0,
    };
    for sql in [
        // Ended where reading stopped, after the stop.
        live_session(name, 1, 1, T0, stop + 2_000, "interrupted"),
        live_session(name, 1, 2, T0 + 1_000, stop + 30_000, "interrupted"),
        // Ended before the stop; started after the resume (open).
        live_session(name, 1, 3, T0 - 60_000, T0 - 1_000, "interrupted"),
        live_session(name, 1, 4, start + 70_000, start + 70_000, "open"),
        // Relay 2: every session ends at the instant reading resumed.
        live_session(name, 2, 6, T0, r, "interrupted"),
        live_session(name, 2, 7, T0 + 1_000, r, "interrupted"),
    ] {
        ch.query(&sql).unwrap();
    }
    let not_ended = |keep: &str, pause: Option<&row4::Pause>| {
        row4::not_ended(
            &row4::stop_sessions(ch, name, stop, keep).unwrap(),
            stop,
            start,
            pause,
        )
    };
    let judged = |n: u64| {
        let r = ROWS.iter().find(|r| r.row == 4).unwrap();
        let m = [
            Measure::new(4, None, "sessions_not_ended_at_stop", json!(n)),
            Measure::new(4, None, "resume_s", json!(4.0)),
            Measure::new(4, None, "epochs_lost", json!(0)),
        ];
        pass::judge(r, &m, None)
    };
    assert_eq!(not_ended("relay = 1", Some(&pause)), Some(0));
    assert_eq!(judged(0), Verdict::Pass);
    assert_eq!(not_ended("relay = 2", Some(&pause)), Some(2));
    assert_eq!(not_ended("relay = 3", Some(&pause)), None);

    // Session 1 moved by hand past the instant reading resumed.
    ch.query(&live_session(name, 1, 1, T0, start + 5_000, "interrupted"))
        .unwrap();
    assert_eq!(not_ended("relay = 1", Some(&pause)), Some(1));
    assert_eq!(
        judged(1),
        Verdict::Fail(vec!["sessions_not_ended_at_stop 1 against 0".to_owned()])
    );
    // A session that never ended across the stop.
    ch.query(&live_session(name, 1, 5, T0 + 2_000, T0 + 2_000, "open"))
        .unwrap();
    assert_eq!(not_ended("relay = 1", Some(&pause)), Some(2));
    // No pause: reading never stopped, so the sessions that ran through the whole stop count: 1 and 5, not 2.
    assert_eq!(not_ended("relay = 1", None), Some(2));
}

// Property: an acknowledged epoch whose sightings are fewer after the stop than before it is lost, by the sightings
// first seen after the W of the epoch before it and up to its own; an epoch acknowledged outside the span and a
// sighting of an import (`src` 1) count not. Source of truth: the epochs and sightings planted here and one deleted
// by hand.
#[test]
fn row4_finds_a_lost_epoch() {
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sightings");
    ch.query(&format!(
        "CREATE TABLE {name}.batch (epoch UInt64, writer String, w DateTime64(3), acked DateTime64(3)) \
         ENGINE = MergeTree ORDER BY epoch"
    ))
    .unwrap();
    for (epoch, w) in [(1, 1_000), (2, 2_000), (3, 3_000), (4, 60_000)] {
        ch.query(&format!(
            "INSERT INTO {name}.batch VALUES ({epoch}, 'live', fromUnixTimestamp64Milli({}), \
             fromUnixTimestamp64Milli({}))",
            T0 + w,
            T0 + w + 500
        ))
        .unwrap();
    }
    for (relay, id, at) in [
        (1, 1, 500),
        (1, 2, 1_500),
        (2, 2, 1_600),
        (1, 3, 2_500),
        (1, 4, 59_000),
    ] {
        ch.query(&sighting(name, relay, id, "live", T0 + at))
            .unwrap();
    }
    ch.query(&format!(
        "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES (1700000000, unhex('{}'), 1, 'req', 1, fromUnixTimestamp64Milli({}), 1, 1)",
        "05".repeat(32),
        T0 + 2_600
    ))
    .unwrap();
    let batch = format!("{name}.batch");
    let counts = || row4::epoch_counts(ch, name, &batch, T0, T0 + 10_000).unwrap();
    let before = counts();
    assert_eq!(before, vec![(1, 1), (2, 2), (3, 1)]);
    assert_eq!(row4::lost(&before, &counts()), 0);
    ch.query(&format!(
        "ALTER TABLE {name}.sightings DELETE WHERE relay = 2 SETTINGS mutations_sync = 2"
    ))
    .unwrap();
    let after = counts();
    assert_eq!(after, vec![(1, 1), (2, 1), (3, 1)]);
    assert_eq!(row4::lost(&before, &after), 1);
}

// Property: row 5 reads what it judges from the tables as the migrations make them: each session with the asked
// window of its filter (no `until`: none), a `relay_status` row with NULL values as not set, the ids recorded on a
// relay that the harness does not hold (false signatures), the held ids with no sighting (the slow reader's burst),
// and the pairs recorded that the served log has only as announced (`neg`) or not at all. Source of truth: the rows
// planted here; the status table is a ClickHouse table of the columns of docs/spec/data.md#postgresql.
#[test]
fn row5_reads_the_record() {
    use bigbrotr_replay::loadtest::row5;
    let db = TempCh::new();
    let (ch, name) = (&db.ch, db.name.as_str());
    db.table("sessions");
    db.table("sightings");
    row0::create(ch, name).unwrap();
    row5::create(ch, name).unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.sessions (id, relay, access, method, filter, started, ended, status) VALUES \
         (1, 7, 'anon', 'neg', '{{\"since\":100,\"until\":200}}', fromUnixTimestamp64Milli({T0}), \
          fromUnixTimestamp64Milli({}), 'inconsistent'), \
         (2, 7, 'anon', 'req', '{{\"kinds\":[1]}}', fromUnixTimestamp64Milli({T0}), \
          fromUnixTimestamp64Milli({T0}), 'open'), \
         (3, 8, 'anon', 'live', '{{\"limit\":0}}', fromUnixTimestamp64Milli({T0}), \
          fromUnixTimestamp64Milli({T0}), 'open')",
        T0 + 5_000
    ))
    .unwrap();
    let got = row5::sessions(ch, name, &[7]).unwrap();
    let mut got: Vec<(u64, Option<u64>, String, String, u64)> = got
        .into_iter()
        .map(|s| (s.since, s.until, s.method, s.status, s.ended - s.started))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            (0, None, "req".into(), "open".into(), 0),
            (100, Some(200), "neg".into(), "inconsistent".into(), 5_000),
        ]
    );

    ch.query(&format!(
        "CREATE TABLE {name}.relay_status (relay Int32, class Nullable(String), depth_limit Nullable(Int64), \
         broad_filters_refused Nullable(Bool)) ENGINE = MergeTree ORDER BY relay"
    ))
    .unwrap();
    ch.query(&format!(
        "INSERT INTO {name}.relay_status VALUES (7, 'paged', 1700000000, true), (8, NULL, NULL, NULL), \
         (9, 'nip77', NULL, false)"
    ))
    .unwrap();
    let table = format!("{name}.relay_status");
    let st = |relay| row5::status(ch, &table, relay).unwrap();
    assert_eq!(
        st(7),
        row5::Status {
            class: Some("paged".into()),
            depth_limit: true,
            broad_filters_refused: Some(true)
        }
    );
    assert_eq!(st(8), row5::Status::default());
    assert_eq!(st(9).broad_filters_refused, Some(false));
    assert_eq!(st(10), row5::Status::default(), "no row");

    // Ids 01 and 02 are held; relay 7 recorded 01 and 03, relay 8 recorded 02 (announced only) and 04 (served).
    let held = |b: u8| {
        let mut e = bigbrotr_replay::fixtures::synthetic(1).remove(0);
        e.id.0 = [b; 32];
        e
    };
    row5::hold(ch, name, "corpus", &[held(1), held(2)]).unwrap();
    for (relay, id) in [(7, 1), (7, 3), (8, 2), (8, 4)] {
        ch.query(&sighting(name, relay, id, "req", T0)).unwrap();
    }
    assert_eq!(
        row5::recorded_not_held(ch, name, name, 7, "corpus").unwrap(),
        1
    );
    assert_eq!(
        row5::held_not_recorded(ch, name, name, 7, "corpus").unwrap(),
        1
    );
    assert_eq!(
        row5::held_not_recorded(ch, name, name, 9, "corpus").unwrap(),
        2
    );
    ch.query(&format!(
        "INSERT INTO {name}.relay_map VALUES ('ws://127.0.2.63:4000', 8)"
    ))
    .unwrap();
    let id = |b: u8| format!("{b:02x}").repeat(32);
    let log = format!(
        "ws://127.0.2.63:4000\t{}\tneg\t{T0}\nws://127.0.2.63:4000\t{}\treq\t{T0}\n",
        id(2),
        id(4)
    );
    row0::load(ch, name, 1_000_005, log.as_bytes()).unwrap();
    assert_eq!(row5::unserved(ch, name, name, &[8]).unwrap(), 1);
}

const PG_RECORD_DDL: &str = include_str!("../../../migrations/postgres/0001_record.sql");

/// The `CREATE TABLE` of `table` in the PostgreSQL migration `ddl`, its comments removed.
fn pg_ddl(ddl: &str, table: &str) -> String {
    let code: String = ddl
        .lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    code.split(';')
        .find(|s| s.contains(&format!("CREATE TABLE {table} (")))
        .unwrap_or_else(|| panic!("{table} in the migration"))
        .to_owned()
}

/// `sql` in `psql` of the PostgreSQL 18 image of compose.yaml, on the network of the host, against the database `db`
/// of the PostgreSQL of `BB_TEST_POSTGRES`; the replay crate has no PostgreSQL client of its own. Returns the rows,
/// tab-separated, as the drill's `psql` prints them.
fn psql(db: &str, sql: &str) -> String {
    use std::io::Write as _;
    let url = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    let (server, _) = url.rsplit_once('/').unwrap();
    let mut child = std::process::Command::new("docker")
        .args([
            "run",
            "--rm",
            "-i",
            "--network",
            "host",
            "postgres:18",
            "psql",
        ])
        .arg(format!("{server}/{db}"))
        .args(["-v", "ON_ERROR_STOP=1", "-q", "-AtF", "\t"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(sql.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "psql {db}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A PostgreSQL database of its own, removed at the end.
struct TempPg(String);

impl Drop for TempPg {
    fn drop(&mut self) {
        psql(
            "postgres",
            &format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.0),
        );
    }
}

// Property: row 5 reads the `relay_status` table of PostgreSQL as the migration makes it, through the `postgresql()`
// table function of the harness (`stack::RELAY_STATUS`) on ClickHouse 26.8: `class` (text) as the class, a
// `depth_limit` (bigint) as set, `broad_filters_refused` (boolean) as true or false, and NULL values and a relay with
// no row as not set. Source of truth: the rows written here by psql into the table of the PostgreSQL schema file.
#[test]
fn row5_reads_relay_status_from_postgresql() {
    use bigbrotr_replay::loadtest::row5;
    let ch = TempCh::new();
    let name = ch.name.clone();
    psql("postgres", &format!("CREATE DATABASE {name}"));
    let _pg = TempPg(name.clone());
    let ddl = pg_ddl(PG_RECORD_DDL, "relay_status");
    psql(
        &name,
        &format!(
            "CREATE TABLE relay (id integer PRIMARY KEY); INSERT INTO relay VALUES (7), (8), (9);\n{ddl};\n\
             INSERT INTO relay_status (relay, at, socket, attempts, class, depth_limit, broad_filters_refused) \
             VALUES (7, now(), 'connected', 0, 'paged', 1700000000, true), \
             (8, now(), 'probe', 0, NULL, NULL, NULL), (9, now(), 'connected', 0, 'nip77', NULL, false);"
        ),
    );
    let table = stack::RELAY_STATUS.replace(
        "'bigbrotr', 'relay_status'",
        &format!("'{name}', 'relay_status'"),
    );
    assert_ne!(table, stack::RELAY_STATUS, "the database of the stack");
    let st = |relay| row5::status(&ch.ch, &table, relay).unwrap();
    assert_eq!(
        st(7),
        row5::Status {
            class: Some("paged".into()),
            depth_limit: true,
            broad_filters_refused: Some(true)
        }
    );
    assert_eq!(st(8), row5::Status::default());
    assert_eq!(
        st(9),
        row5::Status {
            class: Some("nip77".into()),
            depth_limit: false,
            broad_filters_refused: Some(false)
        }
    );
    assert_eq!(st(10), row5::Status::default(), "no row");
}

/// The crash drill's checks on the record tables of the migrations (docs/spec/code.md#crash-drill).
mod crash_drill {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use bigbrotr_replay::loadtest::ch::Ch;
    use bigbrotr_replay::loadtest::crash::{self, Acked, Cycle};

    use super::{PG_RECORD_DDL, T0, TempCh, TempPg, ch_url, pg_ddl, psql};

    /// Insert days: the drill's restart marked `MARKED`, not `UNMARKED`.
    const MARKED: u32 = 20_800;
    const UNMARKED: u32 = 20_801;

    fn hex(b: u8) -> String {
        format!("{b:02x}").repeat(32)
    }

    /// Event `n` of an epoch whose insert day is `ins`: its body, its `id_index` row and a live sighting on relays 1
    /// and 2 received at `ms`, each table in one INSERT per call, as one part.
    fn epoch(db: &TempCh, ins: u32, events: &[(u8, u64)]) {
        let name = &db.name;
        let (mut bodies, mut index, mut sightings) = (Vec::new(), Vec::new(), Vec::new());
        for &(n, ms) in events {
            let id = hex(n);
            bodies.push(format!(
                "(1, unhex('{pk}'), 1700000000, unhex('{id}'), unhex('{sig}'), [], '', 0, 'full', {ins})",
                pk = hex(0xaa),
                sig = "00".repeat(64)
            ));
            index.push(format!(
                "(unhex('{}'), 1700000000, 1, unhex('aaaaaaaa'))",
                &id[..16]
            ));
            for relay in [1, 2] {
                sightings.push(format!(
                    "(1700000000, unhex('{id}'), {relay}, 'live', 0, fromUnixTimestamp64Milli({ms}), {ins}, 1)"
                ));
            }
        }
        let ch = &db.ch;
        ch.query(&format!(
            "INSERT INTO {name}.events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES {}",
            bodies.join(", ")
        ))
        .unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.id_index (id8, created_at, kind, pk4) VALUES {}",
            index.join(", ")
        ))
        .unwrap();
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            sightings.join(", ")
        ))
        .unwrap();
    }

    /// The one part of `sightings` that holds the rows received in `(from, to]`.
    fn part(db: &TempCh, from: i64, to: i64) -> String {
        let part = db
            .ch
            .query(&format!(
                "SELECT DISTINCT _part FROM {}.sightings WHERE first_seen > fromUnixTimestamp64Milli({from}) \
                 AND first_seen <= fromUnixTimestamp64Milli({to})",
                db.name
            ))
            .unwrap();
        let part = part.trim();
        assert!(!part.is_empty() && !part.contains('\n'), "one part: {part}");
        part.to_owned()
    }

    // Property: the drill finds a lost acknowledged epoch and a lost locator row. Three epochs (W at T0 + 1, 2 and
    // 3 s), each its own part; the part of epoch 2 is dropped by hand between the read before the drop and the read
    // after it: the cycle reports `1 lost`. One `id_index` row deleted on the marked day and one on an unmarked day:
    // 2 locator gaps, `1 locator gaps outside marked days`. Rows that no window holds do not count: a live row
    // received after the last W (a copy of the next collect), and a `req` row in the window of epoch 1 (its
    // recovery). Source of truth: the rows planted and removed by hand in the tables of the migration; the part names
    // come from ClickHouse's own `_part`.
    #[test]
    fn detects_a_lost_epoch() {
        let db = TempCh::new();
        for table in ["events", "sightings", "id_index"] {
            db.table(table);
        }
        let (ch, name) = (&db.ch, db.name.as_str());
        // One part per epoch until the drop: a merge would join the parts of two epochs.
        ch.query(&format!("SYSTEM STOP MERGES {name}.sightings"))
            .unwrap();
        let w = |s: i64| i64::try_from(T0).unwrap() + s * 1000;
        epoch(&db, MARKED, &[(1, T0 + 100), (2, T0 + 900)]);
        epoch(&db, MARKED, &[(3, T0 + 1500), (4, T0 + 2000)]);
        epoch(&db, UNMARKED, &[(5, T0 + 2001), (6, T0 + 2999)]);
        let logged = BTreeMap::from([(1, 6), (2, 6), (3, 6)]);
        let acked = crash::acked(&logged, &[(1, w(1)), (2, w(2)), (3, w(3))]);
        let windows = crash::windows(&acked);
        let all = crash::Pinned::new();
        let before = crash::prints(ch, name, &windows, &all).unwrap();
        assert_eq!(before.values().map(|p| p.0).collect::<Vec<_>>(), [4, 4, 4]);
        crash::windows_hold_epochs(&acked, &before).unwrap();

        // The drop: the part of epoch 2's sightings.
        let part = part(&db, w(1), w(2));
        ch.query(&format!("ALTER TABLE {name}.sightings DROP PART '{part}'"))
            .unwrap();
        // Rows of the next collect.
        ch.query(&format!(
            "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             (1700000000, unhex('{}'), 3, 'live', 0, fromUnixTimestamp64Milli({}), {UNMARKED}, 1), \
             (1700000000, unhex('{}'), 3, 'req', 0, fromUnixTimestamp64Milli({}), {UNMARKED}, 1)",
            hex(7),
            w(3) + 1,
            hex(1),
            T0 + 500
        ))
        .unwrap();
        // A second body row of event 1 on the unmarked day (a later copy at another level): its gap stays on the
        // day of its first body row, whose locator insert wrote its row.
        ch.query(&format!(
            "INSERT INTO {name}.events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex('{}'), 1700000000, unhex('{}'), unhex('{}'), [], '', 0, 'lean', {UNMARKED})",
            hex(0xaa),
            hex(1),
            "00".repeat(64)
        ))
        .unwrap();
        // The locator rows that the drop took: event 1 (marked day), event 6 (unmarked).
        for n in [1, 6] {
            ch.query(&format!(
                "DELETE FROM {name}.id_index WHERE id8 = unhex('{}') SETTINGS mutations_sync = 2",
                &hex(n)[..16]
            ))
            .unwrap();
        }

        let after = crash::prints(ch, name, &windows, &all).unwrap();
        let present = crash::present(&acked, &before, &after);
        assert_eq!(present, 2);
        let gaps = crash::gaps(ch, name, w(3)).unwrap();
        // Event 3 and 4 lost their sightings with the part, so they are no acknowledged event any more.
        assert_eq!(gaps, BTreeMap::from([(MARKED, 1), (UNMARKED, 1)]));
        let marked = BTreeSet::from([MARKED]);
        let cycle = Cycle {
            cycle: 1,
            load_s: 180,
            acked_epochs: u64::try_from(acked.len()).unwrap(),
            present_epochs: present,
            judged_rows: 12,
            lost_unsynced_bytes: 1,
            cold_bytes_max: Some(1),
            pinned_relays: 1,
            locator_gaps: gaps.values().sum(),
            locator_gaps_outside_marked: crash::outside(&gaps, &marked),
            skipped_inserts: 0,
            skipped_outside_marked: 0,
            marked_days: marked.into_iter().collect(),
            invariants: Some(0),
            why: None,
        };
        let md = crash::render("dev-test", 1, &[cycle]);
        assert!(
            md.ends_with(
                "✗ 0 of 1 cycles · 3 acknowledged epochs · 1 lost · 1 pinned relays at the kills · 1 locator gaps \
                 outside marked days · 0 skipped locator inserts outside marked days · 0 invariant violations\n"
            ),
            "{md}"
        );

        // The same reads with nothing dropped find nothing.
        assert_eq!(crash::present(&acked, &after, &after), 3);
        let all = BTreeSet::from([MARKED, UNMARKED]);
        assert_eq!(crash::outside(&gaps, &all), 0);
        // An epoch logged without its batch row is lost whatever its rows.
        let cut = crash::acked(&logged, &[(1, w(1)), (2, w(2))]);
        assert_eq!(
            cut.last(),
            Some(&Acked {
                epoch: 3,
                w_ms: None,
                logged_rows: Some(6)
            })
        );
        assert_eq!(crash::present(&cut, &after, &after), 2);
    }

    /// A PostgreSQL database named as `db`, with the `relay` ids 1 to 3 and the tables `cursor` and `marked_day` of
    /// the migrations.
    fn pg_beside(db: &TempCh) -> TempPg {
        psql("postgres", &format!("CREATE DATABASE {}", db.name));
        let pg = TempPg(db.name.clone());
        psql(
            &db.name,
            &format!(
                "CREATE TABLE relay (id integer PRIMARY KEY); INSERT INTO relay VALUES (1), (2), (3);\n{};\n{};",
                pg_ddl(PG_RECORD_DDL, "cursor"),
                pg_ddl(PG_RECORD_DDL, "marked_day")
            ),
        );
        pg
    }

    /// Deletes the live sightings of `relay` with `first_seen` in `[from, to]`, as a drop of the page cache would.
    fn drop_rows(db: &TempCh, relay: u32, from: u64, to: u64) {
        db.ch
            .query(&format!(
                "ALTER TABLE {}.sightings DELETE WHERE relay = {relay} \
                 AND first_seen >= fromUnixTimestamp64Milli({from}) AND first_seen <= fromUnixTimestamp64Milli({to}) \
                 SETTINGS mutations_sync = 2",
                db.name
            ))
            .unwrap();
    }

    // Property: a row of a relay with a `pinned` time P at the kill, received at P (the boundary) or later, inside the
    // window of an acknowledged epoch and dropped after the kill, counts no epoch lost, though the same drop judged
    // with no `pinned` time loses two epochs; its dropped row received at P - 1 ms counts its epoch lost; a dropped
    // row of a relay with no `pinned` time counts its epoch lost, whenever it was received. The pinned times are
    // those of the cursors of PostgreSQL: a NULL `pinned` gives none. Source of truth: the
    // cursor rows written by psql into the table of migrations/postgres/0001_record.sql (`pinned` in Unix ms,
    // crates/store/src/writer/cold.rs), the sightings planted and deleted by hand in the tables of the migration.
    #[test]
    fn pinned_rows_not_counted() {
        let db = TempCh::new();
        for table in ["events", "sightings", "id_index"] {
            db.table(table);
        }
        let _pg = pg_beside(&db);
        let (ch, name) = (&db.ch, db.name.as_str());
        let w = |s: u64| i64::try_from(T0 + s * 1000).unwrap();
        let p = T0 + 1500;
        // Relays 1 and 2 each get a live copy of every event.
        epoch(&db, MARKED, &[(1, T0 + 100), (2, T0 + 900)]);
        epoch(&db, MARKED, &[(5, p - 1), (3, p), (4, T0 + 1800)]);
        epoch(&db, MARKED, &[(6, T0 + 2500)]);
        psql(
            name,
            &format!("INSERT INTO cursor (relay, pos, pinned) VALUES (1, 0, {p}), (3, 0, NULL)"),
        );
        let pinned = crash::pinned_of(&psql(name, crash::PINNED_SQL)).unwrap();
        assert_eq!(pinned, BTreeMap::from([(1, i64::try_from(p).unwrap())]));
        let logged = BTreeMap::from([(1, 4), (2, 6), (3, 2)]);
        let acked = crash::acked(&logged, &[(1, w(1)), (2, w(2)), (3, w(3))]);
        let windows = crash::windows(&acked);
        let unpinned = crash::Pinned::new();
        let read = |pinned: &crash::Pinned| crash::prints(ch, name, &windows, pinned).unwrap();
        let before = read(&pinned);
        // Relay 1 from P on is not judged: events 3, 4 (window 2) and 6 (window 3) count on relay 2 alone.
        assert_eq!(before.values().map(|p| p.0).collect::<Vec<_>>(), [4, 4, 1]);
        let before_all = read(&unpinned);

        // The drop takes relay 1's rows from P on, the boundary included.
        drop_rows(&db, 1, p, T0 + 3000);
        assert_eq!(
            crash::present(&acked, &before, &read(&pinned)),
            3,
            "no epoch lost"
        );
        assert_eq!(
            crash::present(&acked, &before_all, &read(&unpinned)),
            1,
            "judged with no pinned time, epochs 2 and 3 lost"
        );
        // Its row 1 ms before P: epoch 2 lost.
        drop_rows(&db, 1, p - 1, p - 1);
        assert_eq!(crash::present(&acked, &before, &read(&pinned)), 2);
        // Relay 2 has no pinned time: its row of event 6, after P, loses epoch 3.
        drop_rows(&db, 2, T0 + 2500, T0 + 2500);
        assert_eq!(crash::present(&acked, &before, &read(&pinned)), 1);
    }

    // Property: a skip line of an acknowledged epoch whose table and insert day have no `marked_day` row counts in
    // `skipped_outside_marked`; once the epoch transaction's row is there it does not; a skip line of an epoch that was
    // not acknowledged counts in neither count. Source of truth: the `marked_day` rows written by psql into the table
    // of migrations/postgres/0001_record.sql and read back by the drill's own SQL; the skip lines in the form of
    // crates/bigbrotr/src/logs.rs with the fields of the `tracing::warn!` of crates/store/src/writer.rs.
    #[test]
    fn skip_line_needs_marked_day() {
        let db = TempCh::new();
        let _pg = pg_beside(&db);
        let name = db.name.as_str();
        let line = |epoch: u64, ins: u32| {
            format!(
                "{{\"level\":\"WARN\",\"msg\":\"locator insert skipped; its insert day is marked\",\
                 \"table\":\"id_index\",\"ins\":{ins},\"epoch.id\":{epoch}}}\n"
            )
        };
        let acked = crash::acked(&BTreeMap::from([(1, 6)]), &[(1, 1000)]);
        let marked = || crash::marked_of(&psql(name, crash::MARKED_SQL)).unwrap();
        let skip = |log: &str| crash::skipped(log, &acked, &marked());
        let ours = line(1, MARKED);
        assert_eq!(
            skip(&ours),
            crash::Skipped {
                inserts: 1,
                outside_marked: 1
            },
            "no marked_day row"
        );
        // A row of another table, or of another day, does not mark it.
        psql(
            name,
            &format!(
                "INSERT INTO marked_day (tbl, ins, since) VALUES ('tags', {MARKED}, now()), \
                 ('id_index', {UNMARKED}, now())"
            ),
        );
        assert_eq!(skip(&ours).outside_marked, 1);
        psql(
            name,
            &format!(
                "INSERT INTO marked_day (tbl, ins, since) VALUES ('id_index', {MARKED}, now())"
            ),
        );
        assert_eq!(
            skip(&ours),
            crash::Skipped {
                inserts: 1,
                outside_marked: 0
            }
        );
        // Epoch 2 was never acknowledged: its skip, on a day with no row, counts in neither.
        let theirs = line(2, MARKED + 7);
        assert_eq!(skip(&theirs), crash::Skipped::default());
        assert_eq!(skip(&[ours, theirs].concat()).inserts, 1);
    }

    /// Sends `sql` with the query id `id` (`Ch` sends none) from a thread of its own, which returns the answer.
    fn with_query_id(id: &str, sql: &str) -> JoinHandle<String> {
        let url = ch_url();
        let authority = url.trim_start_matches("http://").split('/').next().unwrap();
        let (auth, addr) = authority.rsplit_once('@').unwrap();
        let (user, key) = auth.split_once(':').unwrap();
        let request = format!(
            "POST /?query_id={id} HTTP/1.0\r\nX-ClickHouse-User: {user}\r\nX-ClickHouse-Key: {key}\r\n\
             Content-Length: {}\r\n\r\n{sql}",
            sql.len()
        );
        let addr = addr.to_owned();
        std::thread::spawn(move || {
            let mut tcp = TcpStream::connect(addr).unwrap();
            tcp.write_all(request.as_bytes()).unwrap();
            let mut answer = String::new();
            tcp.read_to_string(&mut answer).unwrap();
            answer
        })
    }

    /// The queries with the id `id` that run on the server.
    fn running(ch: &Ch, id: &str) -> f64 {
        ch.number(&format!(
            "SELECT count() FROM system.processes WHERE query_id = '{id}'"
        ))
        .unwrap()
    }

    /// At its drop, also when the test fails, stops every query whose id starts with `chain:<name>`: the inserts of
    /// the test run until they are stopped.
    struct StopChains<'a>(&'a TempCh);

    impl Drop for StopChains<'_> {
        fn drop(&mut self) {
            let _ = self.0.ch.query(&format!(
                "KILL QUERY WHERE startsWith(query_id, 'chain:{}') SYNC FORMAT Null",
                self.0.name
            ));
        }
    }

    // Property: the reads around a drop in the order of the drill's cycle (`crash::around_the_drop`) count no
    // acknowledged epoch lost for a live row that the start of collect writes into the window of an acknowledged
    // epoch, and still count the epoch whose part the drop took. With cold months the start repair writes such rows:
    // a cold copy of the epoch in flight, received before the last W, here at W of epoch 1, the edge of its window.
    // An insert of the killed collect (its chain id) that runs when the reads begin has ended before them, so it lands
    // nothing between them; one with the chain id of another database (its name starts with this one) runs on. Source
    // of truth: the rows planted and removed by hand in the tables of the migration, the part names of ClickHouse's
    // `_part`, and the queries of `system.processes`.
    #[tokio::test]
    async fn the_start_repair_loses_no_epoch() {
        let db = TempCh::new();
        for table in ["events", "sightings", "id_index"] {
            db.table(table);
        }
        let (ch, name) = (&db.ch, db.name.as_str());
        ch.query(&format!("SYSTEM STOP MERGES {name}.sightings"))
            .unwrap();
        let w = |s: i64| i64::try_from(T0).unwrap() + s * 1000;
        epoch(&db, MARKED, &[(1, T0 + 100), (2, T0 + 900)]);
        epoch(&db, MARKED, &[(3, T0 + 1500), (4, T0 + 2000)]);
        epoch(&db, MARKED, &[(5, T0 + 2001), (6, T0 + 2999)]);
        let logged = BTreeMap::from([(1, 6), (2, 6), (3, 6)]);
        let acked = crash::acked(&logged, &[(1, w(1)), (2, w(2)), (3, w(3))]);
        let dropped = part(&db, w(1), w(2));
        let sighting = |n: u8| {
            format!(
                "INSERT INTO {name}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT 1700000000, unhex('{}'), 3, 'live', 0, fromUnixTimestamp64Milli({}), {UNMARKED}, 1",
                hex(n),
                w(1)
            )
        };

        // Inserts that run until they are stopped; sleepEachRow only paces them, no step of the test waits for it.
        let stop = StopChains(&db);
        let ours = format!("chain:{name}:sightings:token");
        let other = format!("chain:{name}x:sightings:token");
        let endless = format!(
            "{} FROM system.numbers WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1",
            sighting(8)
        );
        let answers = [
            with_query_id(&ours, &endless),
            with_query_id(&other, &endless),
        ];
        // A hang guard, not a measure.
        let deadline = Instant::now() + Duration::from_secs(600);
        while running(ch, &ours) + running(ch, &other) < 2.0 {
            let ended = answers.iter().any(JoinHandle::is_finished);
            assert!(
                !ended && Instant::now() < deadline,
                "the inserts did not start"
            );
        }

        let lose = async {
            assert_eq!(running(ch, &ours), 0.0, "an insert of the killed collect");
            assert_eq!(running(ch, &other), 1.0, "the insert of another database");
            ch.query(&format!(
                "ALTER TABLE {name}.sightings DROP PART '{dropped}'"
            ))
            .map(drop)
        };
        // The start repair: the sighting of the cold copy, at W of epoch 1.
        let start = async { ch.query(&sighting(7)).map(drop) };
        let all = crash::Pinned::new();
        let (judged, ()) = crash::around_the_drop(ch, name, &acked, &all, lose, start)
            .await
            .unwrap();
        assert_eq!(
            judged,
            crash::Judged {
                present_epochs: 2,
                judged_rows: 12
            },
            "epoch 2 lost, epochs 1 and 3 present; their 12 live rows judged"
        );
        // The row of the start repair is in the window of epoch 1 now: a read after the start would count it lost.
        let now = crash::prints(ch, name, &crash::windows(&acked), &all).unwrap();
        assert_eq!(now.get(&w(1)).map(|p| p.0), Some(5));
        // Windows that hold more live rows than the epochs logged stop the reads before the drop.
        let few = crash::acked(
            &BTreeMap::from([(1, 1), (2, 1), (3, 1)]),
            &[(1, w(1)), (2, w(2)), (3, w(3))],
        );
        let e = crash::around_the_drop(ch, name, &few, &all, async { Ok(()) }, async { Ok(()) })
            .await
            .unwrap_err();
        assert!(e.to_string().contains("hold 9 live rows"), "{e}");

        drop(stop);
        let [ours, other] = answers.map(|a| a.join().unwrap());
        for answer in [ours, other] {
            assert!(answer.contains("QUERY_WAS_CANCELLED"), "{answer}");
        }
    }
}

// Property: the pool bytes of the row `idle` are the `bb_permits_bytes` series of each pool in a `/metrics`
// text; a text without the family, or without one pool (a `permits_capacity_bytes` series of it does not stand in),
// is an error, never 0. Source of truth: the text that prometheus-client encodes from the gauges of core, set here.
#[test]
fn idle_pools_from_scrape() {
    use bigbrotr_core::metrics::{BytesGauge, PoolLabel, register};
    use bigbrotr_core::permit::PoolKind;
    use bigbrotr_replay::loadtest::idle::pools_from_scrape;
    use prometheus_client::registry::Registry;

    let encoded = |r: &Registry| {
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, r).unwrap();
        text
    };
    let mut registry = Registry::default();
    let m = register(&mut registry);
    let set =
        |family: &prometheus_client::metrics::family::Family<PoolLabel, BytesGauge>, pool, v| {
            family.get_or_create(&PoolLabel { pool }).set(v);
        };
    let no_series = encoded(&registry);
    let err = pools_from_scrape(&no_series).unwrap_err().to_string();
    assert!(err.contains("no bb_permits_bytes"), "{err}");
    assert!(pools_from_scrape("").is_err());

    set(&m.permits_bytes, PoolKind::History, 4096);
    set(&m.permits_bytes, PoolKind::Live, 0);
    set(&m.permits_capacity_bytes, PoolKind::Message, 64 << 20);
    let text = encoded(&registry);
    assert!(
        text.contains("bb_permits_bytes{pool=\"history\"} 4096"),
        "{text}"
    );
    let err = pools_from_scrape(&text).unwrap_err().to_string();
    assert!(err.contains("pool=\"message\""), "{err}");

    set(&m.permits_bytes, PoolKind::Message, 0);
    assert_eq!(
        pools_from_scrape(&encoded(&registry)).unwrap(),
        [0, 4096, 0]
    );
}

/// A Compose project of the test and its folder, removed at the end.
struct TempStack {
    stack: stack::Stack,
    dir: std::path::PathBuf,
}

impl Drop for TempStack {
    fn drop(&mut self) {
        let _ = self.stack.run(&["down", "-v", "--timeout", "5"]);
        let _ = stack::remove_images(self.stack.project());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The service `collect`: the PostgreSQL 18 image of compose.yaml with the restart policy `on-failure`. On the first
/// start of its container it waits for the file `go` in the folder of the test (`/shared`, as `Shared`), then exits
/// with 1, once; every later start runs on until `TERM`. The product image has no shell, and `docker kill` starts no
/// restart policy. A tmpfs holds the `VOLUME` of the image: a recreate hands an anonymous volume on to the new
/// container, and then neither `rm -v` nor `down -v` removes it (docs/spec/code.md#own-engine).
const EXITS_ONCE: &str = "services:\n  collect:\n    image: postgres:18\n    restart: on-failure\n    \
    tmpfs: [/var/lib/postgresql]\n    volumes: [\".:/shared:ro\"]\n    entrypoint: [\"sh\", \"-c\"]\n    \
    command: [\"trap 'exit 0' TERM; \
    if [ -e /once ]; then sleep 1000000 & wait; exit 0; fi; while [ ! -e /shared/go ]; do sleep 0.05; done; \
    touch /once; exit 1\"]\n";

/// A Compose project of the test, of the compose file `text`, in a folder of its own.
fn temp_stack(text: &str) -> TempStack {
    let name = fresh_name();
    let dir = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    let compose = dir.join("compose.yaml");
    std::fs::write(&compose, text).unwrap();
    let stack = stack::Stack::prepare(&compose, &dir, &[], &[], "24GB", 0.0)
        .unwrap()
        .in_project(&name);
    TempStack { stack, dir }
}

/// A service that Compose builds: the PostgreSQL 18 image of compose.yaml with one label more, tagged with the
/// project as tests/load/compose.yaml tags the collect image.
const BUILT: &str = "services:\n  built:\n    build: {context: ., dockerfile_inline: \"FROM postgres:18\\nLABEL \
    bigbrotr.test=built\\n\"}\n    image: bigbrotr-loadtest/test:${BB_LOAD_TAG:?}\n";

// Property: `remove_images` removes the tag of each image that Compose built for its project, and nothing else: the
// image that another project built from the same file stays, and so does the image that both were built from
// (`postgres:18`); an image that a container still uses stays, and the call fails; a call with nothing to remove is
// no error, as at the end of a run that built nothing. A dropped `TempStack` removes the images of its project too.
// Source of truth: the tags that `docker image ls` lists, and the label `com.docker.compose.project` that
// `docker image inspect` reads on each built image.
#[test]
fn remove_images_takes_only_the_tags_of_its_project() {
    let (a, b) = (temp_stack(BUILT), temp_stack(BUILT));
    let tag = |t: &TempStack| format!("bigbrotr-loadtest/test:{}", t.stack.project());
    let exists = |image: &str| !docker(&["image", "ls", "-q", image]).is_empty();
    for t in [&a, &b] {
        t.stack.run(&["build", "built"]).unwrap();
        let label = docker(&[
            "image",
            "inspect",
            "-f",
            "{{index .Config.Labels \"com.docker.compose.project\"}}",
            &tag(t),
        ]);
        assert_eq!(label, t.stack.project());
    }
    let user = TempContainer(docker(&[
        "run",
        "-d",
        "--name",
        &fresh_name(),
        "--memory",
        "32m",
        "--entrypoint",
        "sh",
        &tag(&a),
        "-c",
        RUNS_ON,
    ]));
    let err = stack::remove_images(a.stack.project())
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("docker image rm"), "{err}");
    assert!(exists(&tag(&a)));
    drop(user);
    stack::remove_images(a.stack.project()).unwrap();
    assert!(!exists(&tag(&a)));
    assert!(exists(&tag(&b)));
    assert!(exists("postgres:18"));
    stack::remove_images(a.stack.project()).unwrap();
    let b_tag = tag(&b);
    drop(b);
    assert!(!exists(&b_tag));
}

/// The services of tests/load/compose.yaml with `migrate` in the busybox image: the shell of the test in place of the
/// product, with every other setting of the service (user, secrets, read-only root, no capability).
const MIGRATE_SHELL: &str =
    "services:\n  migrate:\n    image: busybox:1.37\n    build: !reset null\n";

/// Inside the `migrate` container, for each secret file of the user step: it is owned by the uid of the process, has
/// mode 0600, and that process reads it. Prints one line per file, without its content.
const SECRET_CHECK: &str = "for u in collect census reader reader_public; do f=/run/secrets/ch_$u; \
    [ \"$(stat -L -c '%u %a' \"$f\")\" = \"$(id -u) 600\" ] && cat \"$f\" > /dev/null && echo \"ch_$u ok\" \
    || echo \"ch_$u bad\"; done";

/// The password of the user in the URL `url` of the compose file.
fn url_password(url: &str) -> &str {
    let auth = url.split_once("://").unwrap().1.split_once('@').unwrap().0;
    auth.split_once(':').unwrap().1
}

// Property: the stack gives `migrate` the secret files of its user step (#1888): `ch_collect`, `ch_census`,
// `ch_reader` and `ch_reader_public` of docs/spec/deploy.md#secrets, each a regular file of mode 0600 owned by the
// uid of the harness, with
// the one line of the password that the engine URLs of `migrate` and `collect` hold, so the step changes no login;
// `migrate` runs as that uid and gid, and in its container, with its settings, each file is owned by the uid of the
// process, has mode 0600 and is read. Hostile: a link at the name of a file (it is replaced, its target untouched) and
// an earlier file of mode 0644 with other text. Race: a second prepare in the folder of a run, the files of the first
// open (an open file keeps its whole text, and the name is a new file: never written in place). Restricted: in the
// container a file of mode 0640 fails the check. Source of truth: the file rules of docs/spec/security.md#secrets, the owner of
// /proc/self, the compose file as `docker compose config` resolves it, and `stat` and `id` of busybox.
#[test]
fn migrate_gets_its_secret_files() {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let name = fresh_name();
    let dir = std::env::temp_dir().join(&name);
    let secrets = dir.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    let outside = dir.join("outside");
    std::fs::write(&outside, "untouched\n").unwrap();
    std::os::unix::fs::symlink(&outside, secrets.join("ch_collect")).unwrap();
    let census = secrets.join("ch_census");
    std::fs::write(&census, "other\ntext\n").unwrap();
    std::fs::set_permissions(&census, std::fs::Permissions::from_mode(0o644)).unwrap();

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let shell = dir.join("shell.yaml");
    std::fs::write(&shell, MIGRATE_SHELL).unwrap();
    let prepare = || {
        stack::Stack::prepare(
            &root.join("tests/load/compose.yaml"),
            &dir,
            &[],
            &[],
            "24GB",
            0.0,
        )
        .unwrap()
        .and_file(&shell)
        .in_project(&name)
    };
    let t = TempStack {
        stack: prepare(),
        dir: dir.clone(),
    };

    let me = std::fs::metadata("/proc/self").unwrap();
    let doc: serde_json::Value =
        serde_json::from_str(&t.stack.run(&["config", "--format", "json"]).unwrap()).unwrap();
    let migrate = &doc["services"]["migrate"];
    assert_eq!(migrate["user"], format!("{}:{}", me.uid(), me.gid()));
    let password = url_password(
        migrate["environment"]["BIGBROTR_CLICKHOUSE_URL"]
            .as_str()
            .unwrap(),
    );
    let collect = doc["services"]["collect"]["environment"]["BIGBROTR_CLICKHOUSE_URL"]
        .as_str()
        .unwrap();
    assert_eq!(url_password(collect), password);
    let mounted: Vec<&str> = migrate["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["source"].as_str().unwrap())
        .collect();
    let users = ["collect", "census", "reader", "reader_public"];
    assert_eq!(mounted, users.map(|u| format!("ch_{u}")));
    for user in users {
        let file = secrets.join(format!("ch_{user}"));
        assert_eq!(
            doc["secrets"][format!("ch_{user}")]["file"],
            file.display().to_string()
        );
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(meta.file_type().is_file(), "ch_{user}: not a regular file");
        assert_eq!(meta.mode() & 0o7777, 0o600, "ch_{user}: the mode");
        assert_eq!(meta.uid(), me.uid(), "ch_{user}: the owner");
        assert!(
            std::fs::read_to_string(&file).unwrap() == format!("{password}\n"),
            "ch_{user}: the text"
        );
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched\n");

    // The files of the first prepare stay whole for a reader that opened them; a new open reads the new files.
    let mut first = std::fs::File::open(secrets.join("ch_reader")).unwrap();
    let again = prepare();
    let mut text = String::new();
    first.read_to_string(&mut text).unwrap();
    assert!(
        text == format!("{password}\n"),
        "an open file lost its text"
    );
    let meta = std::fs::metadata(secrets.join("ch_reader")).unwrap();
    assert_eq!((meta.mode() & 0o7777, meta.uid()), (0o600, me.uid()));
    assert_ne!(
        first.metadata().unwrap().ino(),
        meta.ino(),
        "the file was written again in place, where a reader can see a part of it"
    );

    let check = || {
        again
            .run(&[
                "run",
                "--rm",
                "--no-deps",
                "-T",
                "migrate",
                "sh",
                "-c",
                SECRET_CHECK,
            ])
            .unwrap()
    };
    assert_eq!(
        check(),
        "ch_collect ok\nch_census ok\nch_reader ok\nch_reader_public ok\n"
    );
    std::fs::set_permissions(&census, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(
        check(),
        "ch_collect ok\nch_census bad\nch_reader ok\nch_reader_public ok\n"
    );
}

// Property: the reading of the row `idle` (`collect_container`, `collect_started_ms`) is equal at two reads with no
// start between them; a start by the restart policy and a `docker restart` each change the start time and keep the
// container; a recreated service changes the container; no container is an error, not a reading. Neither container
// mounts a volume, so the test leaves none. Source of truth: the `die` and `start` events of Docker, the container Ids
// that `docker compose` prints, and the mounts that `docker inspect` lists.
#[test]
fn every_start_of_a_service_changes_its_reading() {
    use bigbrotr_replay::loadtest::idle::reading;

    let t = temp_stack(EXITS_ONCE);
    let s = &t.stack;
    s.run(&["up", "-d", "--wait", "--wait-timeout", "120"])
        .unwrap();
    let a = reading(s, "collect").unwrap();
    assert!(a.started_ms > 0);
    assert_eq!(reading(s, "collect").unwrap(), a);
    let id = a.container.clone();
    assert_eq!(volumes(&id), Vec::<String>::new());

    let mut events = Events::follow(&id);
    std::fs::write(t.dir.join("go"), b"").unwrap();
    assert_eq!(events.next("die"), "1");
    events.next("start");
    let policy = reading(s, "collect").unwrap();
    assert_eq!(policy.container, a.container);
    assert_ne!(policy.started_ms, a.started_ms);

    docker(&["restart", &id]);
    let restarted = reading(s, "collect").unwrap();
    assert_eq!(restarted.container, a.container);
    assert_ne!(restarted.started_ms, policy.started_ms);

    s.run(&[
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "120",
        "--force-recreate",
        "collect",
    ])
    .unwrap();
    let recreated = reading(s, "collect").unwrap();
    let ids = s.run(&["ps", "-a", "-q", "--no-trunc", "collect"]).unwrap();
    assert_eq!(recreated.container, ids.trim());
    assert_ne!(recreated.container, a.container);

    assert_eq!(volumes(&recreated.container), Vec::<String>::new());

    s.run(&["rm", "-s", "-f", "collect"]).unwrap();
    let err = reading(s, "collect").unwrap_err().to_string();
    assert!(err.contains("no container of collect"), "{err}");
}

/// The cells of row `row` of the table of docs/EXIT.md under the anchor `stage` (`v0.3`): the check and the pass
/// value.
fn stage_row(stage: &str, row: u8) -> (String, String) {
    let table = EXIT
        .split(&format!("<a id=\"{stage}\"></a>"))
        .nth(1)
        .unwrap_or_else(|| panic!("docs/EXIT.md has the anchor {stage}"));
    let head = format!("| {row} |");
    let line = table
        .lines()
        .find(|l| l.starts_with(&head))
        .unwrap_or_else(|| panic!("row {row} of {stage}"));
    let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
    (cells[1].to_owned(), cells[2].to_owned())
}

/// Row 0 of the harness (every item of the library module, which the tests above call), and the tests of its check
/// over held history.
mod row0 {
    use std::net::{Ipv4Addr, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use bigbrotr_core::{Event, Kind};
    pub(crate) use bigbrotr_replay::loadtest::row0::*;
    use bigbrotr_replay::{Config, Handle, History, Rate, Server, Store, fixtures};
    use negentropy::{Id, Negentropy, NegentropyStorageVector};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::{self, Message};

    use super::{T0, TempCh};

    /// The `created_at` of the windows of these tests.
    pub(super) const T: u64 = fixtures::SYNTHETIC_BASE;
    const MAX_EVENT_SIZE: usize = 524_288;

    pub(super) fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A signed event at `at` of `kind`; `n` makes it unique.
    pub(super) fn event(n: u32, at: u64, kind: u16) -> Event {
        let k = &fixtures::keys()[0];
        let tags = vec![vec!["p".to_owned(), hex(&[7; 32])]];
        fixtures::signed(k, at, Kind(kind), tags, format!("held {n}"))
    }

    /// The store of the events, each on the relays given, built as the history export gives it, in a folder of its
    /// own; one relay per rank.
    pub(super) struct TempStore {
        pub(super) dir: PathBuf,
        pub(super) store: Arc<Store>,
    }

    impl TempStore {
        pub(super) fn new(events: &[(&Event, &[u16])], relays: usize) -> TempStore {
            let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(super::fresh_name());
            std::fs::create_dir_all(&dir).unwrap();
            let mut sorted = events.to_vec();
            sorted.sort_by_key(|(e, _)| (e.created_at, e.id));
            let lines: Vec<u8> = sorted
                .iter()
                .flat_map(|(e, on)| {
                    let on: Vec<String> = on.iter().map(u16::to_string).collect();
                    [on.join(",").as_bytes(), b"\t", &e.to_json(), b"\n"].concat()
                })
                .collect();
            std::fs::write(dir.join("export.tsv"), lines).unwrap();
            let (store, _) = Store::build(
                &[dir.join("export.tsv")],
                &dir.join("store"),
                relays,
                MAX_EVENT_SIZE,
                2,
                &|_| false,
            )
            .unwrap();
            TempStore {
                dir,
                store: Arc::new(store),
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A closed session row of the record.
    fn session(
        db: &TempCh,
        id: u64,
        relay: u32,
        method: &str,
        window: (u64, u64),
        missing: u64,
        unserved: &[&Event],
    ) {
        let unserved: Vec<String> = unserved
            .iter()
            .map(|e| format!("unhex('{}')", hex(&e.id.0)))
            .collect();
        db.ch
            .query(&format!(
                "INSERT INTO {}.sessions (id, relay, method, status, t_from, t_to, started, ended, missing, unserved) \
                 SELECT {id}, {relay}, '{method}', 'ok', {}, {}, fromUnixTimestamp64Milli({T0}), \
                 fromUnixTimestamp64Milli({}), {missing}, CAST([{}], 'Array(FixedString(32))')",
                db.name,
                window.0,
                window.1,
                T0 + 1_000,
                unserved.join(", ")
            ))
            .unwrap();
    }

    /// A local sighting of each event of `events` on `relay`, first seen at `ms`, in one insert.
    fn sightings(db: &TempCh, relay: u32, events: &[&Event], method: &str, ms: u64) {
        if events.is_empty() {
            return;
        }
        let rows: Vec<String> = events
            .iter()
            .map(|e| {
                format!(
                    "({}, unhex('{}'), {relay}, '{method}', 0, fromUnixTimestamp64Milli({ms}), 1, {})",
                    e.created_at,
                    hex(&e.id.0),
                    e.kind.0
                )
            })
            .collect();
        db.ch
            .query(&format!(
                "INSERT INTO {}.sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
                db.name,
                rows.join(", ")
            ))
            .unwrap();
    }

    fn unsight(db: &TempCh, relay: u32, e: &Event) {
        db.ch
            .query(&format!(
                "ALTER TABLE {}.sightings DELETE WHERE relay = {relay} AND id = unhex('{}') \
                 SETTINGS mutations_sync = 2",
                db.name,
                hex(&e.id.0)
            ))
            .unwrap();
    }

    /// A record of sightings and sessions, with the harness tables in the same database.
    fn record() -> TempCh {
        let db = TempCh::new();
        db.table("sightings");
        db.table("sessions");
        create(&db.ch, &db.name).unwrap();
        db
    }

    /// `(missing, unserved)` of row 0 over the held history of the store, registry relay `1 + rank` for each rank.
    fn judged(db: &TempCh, store: &Store) -> (u64, u64) {
        let relays: Vec<(u32, usize)> = (0..store.relays())
            .map(|r| (u32::try_from(r + 1).unwrap(), r))
            .collect();
        let planted = |_: &_| Ok(super::PLANTED);
        let c = held(&db.ch, &db.name, &db.name, store, &relays, planted).unwrap();
        assert_eq!(c.extra, 0);
        (c.missing, c.unserved)
    }

    // Property: every event that a store relay holds in the window of an `ok` `req` session needs a sighting of that
    // relay: 3 held in the window with sightings for 2 give `missing` 1; an event outside the window and its sighting
    // change nothing, and neither does a sighting of the third event on another relay; a sighting written after the
    // session row, in a later epoch, counts; each count carries the bound that it is given. Source of truth: the store,
    // the rows and the bound planted by hand, read against docs/spec/code.md#load-row3 and the window `[t_from, t_to)`
    // of docs/spec/data.md#sessions, and `system.query_log`.
    #[test]
    fn held_without_sighting_is_missing() {
        let db = record();
        let inside: Vec<Event> = (0..3).map(|n| event(n, T + 1 + u64::from(n), 1)).collect();
        let outside = event(3, T + 20, 1);
        let mut on: Vec<(&Event, &[u16])> = inside.iter().map(|e| (e, &[0u16][..])).collect();
        on.push((&outside, &[0]));
        let held = TempStore::new(&on, 1);
        session(&db, 7, 1, "req", (T, T + 10), 0, &[]);
        assert_eq!(judged(&db, &held.store), (3, 0));
        sightings(&db, 1, &[&inside[0], &inside[1]], "req", T0 + 10);
        assert_eq!(judged(&db, &held.store), (1, 0));
        sightings(&db, 1, &[&outside], "req", T0 + 10);
        sightings(&db, 2, &[&inside[2]], "req", T0 + 10);
        assert_eq!(judged(&db, &held.store), (1, 0));
        // The last copy arrives after the session row, in a later epoch.
        sightings(&db, 1, &[&inside[2]], "req", T0 + 60_000);
        assert_eq!(judged(&db, &held.store), (0, 0));
        let planted = &super::PLANTED;
        let planted = (planted.query, planted.join, "grace_hash".to_owned());
        assert_eq!(super::row0_settings(&db.ch, &db.name, 4), vec![planted; 4]);
    }

    // Property: an `ok` `neg` session vouches for held ids without a sighting only as far as it counted them: with
    // `missing` 2 and both ids in `unserved` they are unserved, not missing; with 3 ids without a sighting and
    // `missing` 2 all 3 are missing; with 2 without a sighting of which one is listed, the other is missing; above the
    // limit of the list (100) the count alone vouches. Source of truth: the session rows planted by hand, read against
    // docs/spec/collect.md#nip77, "Unserved ids", and docs/spec/data.md#sessions.
    #[test]
    fn unserved_is_not_missing() {
        let e: Vec<Event> = (0..4).map(|n| event(n, T + 1 + u64::from(n), 1)).collect();
        let on: Vec<(&Event, &[u16])> = e.iter().map(|e| (e, &[0u16][..])).collect();
        let held = TempStore::new(&on, 1);
        let case = |missing: u64, unserved: &[&Event], sighted: &[&Event]| {
            let db = record();
            session(&db, 9, 1, "neg", (T, T + 10), missing, unserved);
            sightings(&db, 1, sighted, "req", T0 + 10);
            judged(&db, &held.store)
        };
        assert_eq!(case(2, &[&e[0], &e[1]], &[&e[2], &e[3]]), (0, 2));
        assert_eq!(case(2, &[&e[0], &e[1]], &[&e[2]]), (3, 0));
        assert_eq!(case(2, &[&e[0], &e[1]], &[&e[1], &e[2]]), (1, 1));
        assert_eq!(case(150, &[], &[&e[3]]), (0, 3));
        assert_eq!(case(150, &[], &[]), (0, 4));
        // A `neg` session whose visit ended first is judged over its stretch as an `ok` one is.
        for (missing, want) in [(2, (0, 2)), (1, (2, 0))] {
            let db = record();
            session(&db, 9, 1, "neg", (T, T + 10), missing, &[&e[0], &e[1]]);
            db.ch
                .query(&format!(
                    "ALTER TABLE {}.sessions UPDATE status = 'no_credit' WHERE id = 9 SETTINGS mutations_sync = 2",
                    db.name
                ))
                .unwrap();
            sightings(&db, 1, &[&e[2], &e[3]], "req", T0 + 10);
            assert_eq!(judged(&db, &held.store), want);
        }
        // A `req` session counts no id unserved.
        let db = record();
        session(&db, 9, 1, "req", (T, T + 10), 2, &[&e[0], &e[1]]);
        sightings(&db, 1, &[&e[2], &e[3]], "req", T0 + 10);
        assert_eq!(judged(&db, &held.store), (2, 0));
    }

    // Property: the window of a session is `[t_from, t_to)`: a held event at `t_from` is judged, one at `t_to` is not;
    // kinds 4 and 1059, restricted, are judged like any kind. Source of truth: docs/spec/data.md#sessions and
    // docs/spec/collect.md#restricted (a live or history copy of a restricted kind is recorded), with the store and
    // the rows planted by hand.
    #[test]
    fn window_edges() {
        let db = record();
        let first = event(0, T, 1);
        let last = event(1, T + 10, 1);
        let dm = event(2, T + 4, 4);
        let wrap = event(3, T + 5, 1059);
        let on: Vec<(&Event, &[u16])> = [&first, &last, &dm, &wrap]
            .into_iter()
            .map(|e| (e, &[0u16][..]))
            .collect();
        let held = TempStore::new(&on, 1);
        session(&db, 5, 1, "req", (T, T + 10), 0, &[]);
        assert_eq!(judged(&db, &held.store), (3, 0));
        sightings(&db, 1, &[&first, &dm, &wrap], "req", T0 + 10);
        assert_eq!(judged(&db, &held.store), (0, 0));
        unsight(&db, 1, &wrap);
        assert_eq!(judged(&db, &held.store), (1, 0));
    }

    pub(super) fn connect(handle: &Handle, relay: usize) -> tungstenite::WebSocket<TcpStream> {
        let tcp = TcpStream::connect(handle.addr(relay)).unwrap();
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(60)))
            .unwrap();
        tungstenite::client(handle.url(relay), tcp).unwrap().0
    }

    pub(super) fn recv(ws: &mut tungstenite::WebSocket<TcpStream>) -> Value {
        loop {
            if let Message::Text(text) = ws.read().unwrap() {
                return serde_json::from_str(text.as_str()).unwrap();
            }
        }
    }

    /// The events of a `REQ` before its `EOSE`.
    pub(super) fn events(ws: &mut tungstenite::WebSocket<TcpStream>, req: &Value) -> Vec<Event> {
        ws.send(Message::text(req.to_string())).unwrap();
        let mut got = Vec::new();
        loop {
            let msg = recv(ws);
            if msg[0] == "EOSE" {
                return got;
            }
            assert_eq!(msg[0], "EVENT", "{msg}");
            got.push(
                bigbrotr_core::parse(msg[2].to_string().as_bytes())
                    .unwrap()
                    .event,
            );
        }
    }

    // Property: the check can fail on a real session: a client walks relay 2 of a store by a `REQ` page and takes the
    // ids of relay 1 by NIP-77 and their bodies by `ids`, the record gets a sighting per copy received and an `ok`
    // session per walk, and row 0 finds nothing missing; one sighting deleted (`ALTER TABLE ... DELETE`) then makes
    // `missing` 1. Source of truth: the frames that the store relays sent on the sockets, and the planted loss.
    #[test]
    fn planted_loss_found() {
        let e: Vec<Event> = (0..40)
            .map(|n| {
                event(
                    n,
                    T + u64::from(n % 10),
                    [1, 4, 7][usize::try_from(n % 3).unwrap()],
                )
            })
            .collect();
        let on: Vec<(&Event, &[u16])> = e
            .iter()
            .enumerate()
            .map(|(i, e)| (e, if i % 2 == 0 { &[0u16, 1][..] } else { &[1][..] }))
            .collect();
        let held = TempStore::new(&on, 2);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let config = Config {
            corpus: Vec::new(),
            relays: 2,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        let history = History {
            store: Arc::clone(&held.store),
            first: 0,
        };
        let server = rt
            .block_on(Server::spawn_history_on(
                Ipv4Addr::LOCALHOST,
                config,
                history,
            ))
            .unwrap();
        let db = record();
        let window = (T, T + 10);
        // Relay 1 (rank 0) by REQ: one page of up to 500.
        let mut ws = connect(&server, 0);
        let page = events(
            &mut ws,
            &json!(["REQ", "walk", {"since": window.0, "until": window.1 - 1, "limit": 500}]),
        );
        assert_eq!(page.len(), 20);
        sightings(&db, 1, &page.iter().collect::<Vec<_>>(), "req", T0 + 10);
        session(&db, 1, 1, "req", window, 0, &[]);
        // Relay 2 (rank 1) by NIP-77 with an empty local set, then the bodies by ids.
        let mut ws = connect(&server, 1);
        let mut set = NegentropyStorageVector::new();
        set.seal().unwrap();
        let mut client = Negentropy::owned(set, 0).unwrap();
        let filter = json!({"since": window.0, "until": window.1 - 1});
        let mut next = json!(["NEG-OPEN", "sync", filter, hex(&client.initiate().unwrap())]);
        let mut need = Vec::new();
        loop {
            ws.send(Message::text(next.to_string())).unwrap();
            let msg = recv(&mut ws);
            assert_eq!(msg[0], "NEG-MSG", "{msg}");
            let frame: Vec<u8> = (0..msg[2].as_str().unwrap().len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&msg[2].as_str().unwrap()[i..i + 2], 16).unwrap())
                .collect();
            let (mut have, mut needed) = (Vec::new(), Vec::new());
            let out = client
                .reconcile_with_ids(&frame, &mut have, &mut needed)
                .unwrap();
            need.extend(needed.iter().map(|id: &Id| hex(&id.to_bytes())));
            match out {
                Some(out) => next = json!(["NEG-MSG", "sync", hex(&out)]),
                None => break,
            }
        }
        assert_eq!(need.len(), 40);
        let bodies = events(&mut ws, &json!(["REQ", "bodies", {"ids": need}]));
        assert_eq!(bodies.len(), 40);
        sightings(&db, 2, &bodies.iter().collect::<Vec<_>>(), "neg", T0 + 10);
        session(&db, 2, 2, "neg", window, 0, &[]);
        assert_eq!(judged(&db, &held.store), (0, 0));
        unsight(&db, 2, &bodies[17]);
        assert_eq!(judged(&db, &held.store), (1, 0));
        drop(server);
    }
}

mod readload {
    use std::sync::Arc;

    use bigbrotr_replay::cases::Cases;
    use bigbrotr_replay::loadtest::ch::Ch;
    use bigbrotr_replay::loadtest::pass::{self, Item, READ, Verdict};
    use bigbrotr_replay::loadtest::readload::{
        COPIES, Clients, FED_EVENTS_PER_S, POINT_CLIENTS, PhaseMeasures, Read, SCAN_CLIENTS,
        chain_of, each_lookup_answers, lookup_ids, measures_of,
    };

    use super::{TempCh, TempStack, code_md_measures, numbers, row0, stage_row, temp_stack};

    // Property: the ids that the lookup clients draw from are the `n` ids of the served log with the least
    // `cityHash64`: with no line, none; with a log inside the part of the hash range that `lookup_ids` groups
    // (4 x n x COPIES lines); and with a log 75 times larger, each id with COPIES lines, one with a single line.
    // Source of truth: the GROUP BY of the whole log, ordered by the hash, which ClickHouse answers on its own.
    #[test]
    fn lookup_ids_are_the_least_hashes() {
        let db = TempCh::new();
        let (ch, name) = (&db.ch, db.name.as_str());
        row0::create(ch, name).unwrap();
        let n: u64 = 20;
        let whole = || {
            let ids = ch
                .query(&format!(
                    "SELECT lower(hex(id)) FROM {name}.served GROUP BY id ORDER BY cityHash64(id) LIMIT {n}"
                ))
                .unwrap();
            ids.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        assert!(lookup_ids(ch, name, n).unwrap().is_empty());
        let fill = |ids: u64| {
            ch.query(&format!(
                "INSERT INTO {name}.served SELECT concat('ws://127.0.2.', toString(c), ':4000'), \
                 unhex(repeat(leftPad(lower(hex(e)), 4, '0'), 16)), 'live', 0, 1 \
                 FROM (SELECT intDiv(number, {COPIES}) AS e, number % {COPIES} AS c FROM numbers({ids} * {COPIES}))"
            ))
            .unwrap();
        };
        fill(30);
        assert_eq!(lookup_ids(ch, name, n).unwrap(), whole());
        ch.query(&format!("TRUNCATE TABLE {name}.served")).unwrap();
        fill(6_000);
        ch.query(&format!(
            "INSERT INTO {name}.served VALUES ('ws://127.0.2.1:4000', unhex(repeat('ffff', 16)), 'live', 0, 1)"
        ))
        .unwrap();
        let least = lookup_ids(ch, name, n).unwrap();
        assert_eq!(least.len(), 20);
        assert_eq!(least, whole());
    }

    // Property: the pass values of the read load are the numbers of the pass cell of row 17 of docs/EXIT.md#v0.3
    // in their order, its setup (300,000 sightings/s and 20,000 events/s fed, 128 and 32 clients) the numbers of
    // its check cell, and the names the harness writes those of the row `read` of docs/spec/code.md#load-report.
    // Source of truth: the two documents, read by the parser of `pass_values_match_exit_md`, which shares no code
    // with the harness.
    #[test]
    fn read_pass_values_match_exit_md() {
        let (check, passes) = stage_row("v0.3", 17);
        assert_eq!(READ.stage, "v0.3");
        let ours: Vec<f64> = READ
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Pass { exit, .. } => Some(*exit),
                Item::Setup(n) => Some(*n),
                Item::Check { .. } => None,
            })
            .collect();
        assert_eq!(ours, numbers(&passes), "{passes}");
        let setup = numbers(&check);
        let fed = FED_EVENTS_PER_S * f64::from(u32::try_from(COPIES).unwrap());
        assert_eq!(setup[..2], [fed, FED_EVENTS_PER_S], "{check}");
        let clients = [POINT_CLIENTS, SCAN_CLIENTS].map(|c| f64::from(u32::try_from(c).unwrap()));
        assert_eq!(setup[setup.len() - 2..], clients, "{check}");

        let names: Vec<String> = measures_of(&vec![phase(300_000.0, 20_000.0); 3])
            .iter()
            .filter(|m| m.keys.is_empty())
            .map(|m| m.name.clone())
            .collect();
        let mut spec: Vec<String> = code_md_measures("read")
            .into_iter()
            .filter(|n| !n.starts_with("phase_"))
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        spec.sort();
        assert_eq!(sorted, spec);
        for name in pass::measures_of(&READ) {
            assert!(names.iter().any(|n| n == name), "{name} is written");
        }
    }

    fn phase(sightings: f64, events: f64) -> PhaseMeasures {
        PhaseMeasures {
            fed_events_per_s: 20_000.0,
            fed_sightings_per_s: 300_000.0,
            events_per_s: events,
            sightings_per_s: sightings,
            epochs: 600,
            chain_p50_s: Some(0.6),
            point_p99_ms: Some(150.0),
            relays_of_event_p99_ms: Some(400.0),
            scan_p99_ms: Some(4000.0),
            reads: 1000,
            refused: 0,
            failed: 0,
        }
    }

    // Property: the judge of row 17 passes a run whose writer keeps its rate in phase 3 and fails one whose phase 3
    // writer rate falls below phase 1, in sightings or in events, naming that measure; a run without phase 3 (no
    // scans ran) is not run, never passed, and so is a run whose writer sealed no epoch in phase 2; a lookup p99 in
    // phase 2 over its limit fails though phase 3 is fast; the epochs of a phase read as a count and a p50, a NaN
    // or a cut answer is a harness error.
    // Source of truth: the pass values of docs/EXIT.md#v0.3 row 17 and rates planted here.
    #[test]
    fn judge_fails_a_planted_drop() {
        let judge = |p: &[PhaseMeasures]| pass::judge_as("read", &READ, &measures_of(p), None);
        let kept = phase(300_000.0, 20_000.0);
        assert_eq!(
            judge(&[kept.clone(), kept.clone(), kept.clone()]),
            Verdict::Pass
        );
        for (dropped, name) in [
            (phase(299_000.0, 20_000.0), "writer_sightings_per_s"),
            (phase(300_000.0, 19_900.0), "writer_events_per_s"),
        ] {
            let Verdict::Fail(why) = judge(&[kept.clone(), kept.clone(), dropped]) else {
                panic!("a drop of phase 3 passes");
            };
            assert_eq!(why.len(), 1, "{why:?}");
            assert!(why[0].starts_with(name), "{why:?}");
        }
        assert!(matches!(
            judge(&[kept.clone(), kept.clone()]),
            Verdict::NotRun(_)
        ));
        // A writer that stalls in phase 2 seals no epoch there: no chain p50, so the row is not run, never passed,
        // though phases 1 and 3 are fast.
        let mut stalled = kept.clone();
        (stalled.epochs, stalled.chain_p50_s) = chain_of("0\t\\N\n").unwrap();
        assert_eq!((stalled.epochs, stalled.chain_p50_s), (0, None));
        assert!(matches!(
            judge(&[kept.clone(), stalled, kept.clone()]),
            Verdict::NotRun(_)
        ));
        assert_eq!(chain_of("12\t0.8\n").unwrap(), (12, Some(0.8)));
        for bad in ["3\tnan", "", "x\t1", "2\t\\N\textra"] {
            assert!(chain_of(bad).is_err(), "{bad:?}");
        }
        let mut slow = kept.clone();
        slow.point_p99_ms = Some(201.0);
        let Verdict::Fail(why) = judge(&[kept.clone(), slow, kept.clone()]) else {
            panic!("a slow phase 2 passes");
        };
        assert!(why[0].starts_with("point_p99_ms"), "{why:?}");
    }

    /// The `mem_limit` of `ENGINE`, 2g.
    const ENGINE_MEMORY: u64 = 2 << 30;

    /// A ClickHouse 26.8 of the test's own Compose project: the user `reader` is global, so the test makes it on an
    /// engine that no other test shares. Under a memory limit, on a port of 127.0.0.1 that Docker chooses
    /// (docs/spec/code.md#own-engine).
    const ENGINE: &str = "services:\n  clickhouse:\n    image: clickhouse/clickhouse-server:26.8\n    \
        mem_limit: 2g\n    ports: [\"127.0.0.1::8123\"]\n    environment: {CLICKHOUSE_USER: bigbrotr, \
        CLICKHOUSE_PASSWORD: bigbrotr, CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT: \"1\"}\n    healthcheck: {test: \
        [\"CMD-SHELL\", \"clickhouse-client --host \\\"$$(hostname -i)\\\" --user bigbrotr --password bigbrotr -q \
        'SELECT 1'\"], interval: 1s, retries: 120}\n";

    /// The stack of `ENGINE`, up, and its admin client.
    fn reader_engine() -> (TempStack, Ch) {
        let engine = temp_stack(ENGINE);
        engine
            .stack
            .run(&["up", "-d", "--wait", "--wait-timeout", "120"])
            .unwrap();
        let memory = std::fs::read_to_string(
            engine
                .stack
                .cgroup("clickhouse")
                .unwrap()
                .join("memory.max"),
        )
        .unwrap();
        assert_eq!(memory.trim(), ENGINE_MEMORY.to_string());
        let addr = engine.stack.run(&["port", "clickhouse", "8123"]).unwrap();
        let admin = Ch::parse(&format!("http://bigbrotr:bigbrotr@{}", addr.trim())).unwrap();
        (engine, admin)
    }

    /// The client of the user `name` of the engine, which this makes with `settings` (empty: none).
    fn user(engine: &TempStack, admin: &Ch, name: &str, settings: &str) -> Ch {
        admin
            .query(&format!(
                "CREATE USER {name} IDENTIFIED WITH sha256_password BY 'bigbrotr' {settings}"
            ))
            .unwrap();
        admin
            .query(&format!("GRANT SELECT ON *.* TO {name}"))
            .unwrap();
        let addr = engine.stack.run(&["port", "clickhouse", "8123"]).unwrap();
        Ch::parse(&format!("http://{name}:bigbrotr@{}", addr.trim())).unwrap()
    }

    /// The distinct queries of the clients in the query log that hold `filter`: each sample names its own read, and
    /// the clients' queries contain `FROM bb.`, the test's own do not.
    fn client_queries(admin: &Ch, filter: &str) -> f64 {
        admin.query("SYSTEM FLUSH LOGS").unwrap();
        admin
            .number(&format!(
                "SELECT uniqExact(query_id) FROM system.query_log \
                 WHERE position(query, concat('FROM ', 'bb.')) > 0 AND {filter}"
            ))
            .unwrap()
    }

    // Property: every query of the read load clients reaches ClickHouse as `reader`, none as the admin user of the
    // stack: the query log holds exactly the queries the clients asked, each with the user `reader`. The reads fail
    // here (the engine has no `bb` views), and a failed query is logged with its user too. Source of truth:
    // `system.query_log` of the engine, against the reads the clients counted.
    fn clients_are_reader(engine: &TempStack, admin: &Ch) {
        let reader = user(engine, admin, "reader", "");
        let ids = Arc::new(vec!["ab".repeat(32)]);
        let clients = Clients::start(&reader, 2, 1, ids, Arc::new(vec![1]));
        let count = |filter: &str| client_queries(admin, filter);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while count("1") < 30.0 {
            assert!(std::time::Instant::now() < deadline, "no 30 reads in 120 s");
        }
        let samples = clients.stop();
        let asked: u32 = samples.iter().map(|s| 1 + s.refused).sum();
        assert!(samples.iter().any(|s| s.read == Read::EventById));
        assert!(samples.iter().any(|s| Read::SCANS.contains(&s.read)));
        assert_eq!(
            count("1"),
            f64::from(asked),
            "every read is in the log once"
        );
        assert_eq!(count("user = 'reader'"), f64::from(asked));
        assert_eq!(count("user = 'bigbrotr'"), 0.0, "no read as the admin user");
    }

    // Property: a read that `reader` refuses when the clients stop is asked again until it runs, and its sample holds
    // each ask: the reads still refused at the end of a phase are its longest waits, and they count in its latency
    // (docs/spec/code.md#load-report, `phase_refused`). With 1 slot, which a query of the test holds, the 3 clients
    // are refused across the stop; they ask again 30 times more after it; once the slot is free, the query log holds
    // exactly the asks that their samples count. The clients have a user of this case, `one_slot`, so the log tells
    // their asks from those of the other case. Source of truth: `system.query_log` of the engine (refused asks have
    // the code 202 there), against the asks of the samples.
    fn a_read_refused_at_the_stop_runs(engine: &TempStack, admin: &Ch) {
        let settings = "SETTINGS max_concurrent_queries_for_user = 1";
        let reader = user(engine, admin, "one_slot", settings);
        let ids = Arc::new(vec!["ab".repeat(32)]);
        let clients = Clients::start(&reader, 2, 1, ids, Arc::new(vec![1]));
        let count =
            |filter: &str| client_queries(admin, &format!("user = 'one_slot' AND {filter}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let before_deadline = |what: &str| {
            assert!(std::time::Instant::now() < deadline, "{what} in 120 s");
        };
        // The test holds the one slot with a query that runs until it is killed.
        let holder = std::thread::spawn({
            let reader = reader.clone();
            move || {
                loop {
                    match reader.query("SELECT count() FROM system.numbers") {
                        Err(e) if e.to_string().contains("Code: 202.") => {}
                        other => return other,
                    }
                }
            }
        });
        let held = "SELECT count() FROM system.processes WHERE user = 'one_slot' \
                    AND position(query, 'system.numbers') > 0";
        while admin.number(held).unwrap() < 1.0 {
            before_deadline("the slot held");
        }
        let stopped = std::thread::spawn(move || clients.stop());
        // Refused asks logged after the stop: the clients ask again while the slot is held. The host and the engine
        // read one clock.
        let after_stop = format!(
            "exception_code = 202 AND event_time_microseconds > fromUnixTimestamp64Micro({})",
            super::now_ms() * 1000
        );
        while count(&after_stop) < 30.0 {
            before_deadline("30 refused asks after the stop");
        }
        admin
            .query(
                "KILL QUERY WHERE user = 'one_slot' AND position(query, 'system.numbers') > 0 SYNC",
            )
            .unwrap();
        let samples = stopped.join().unwrap();
        assert!(holder.join().unwrap().is_err(), "the holder was killed");
        let asked: u32 = samples.iter().map(|s| 1 + s.refused).sum();
        assert!(samples.iter().any(|s| s.refused > 0));
        assert_eq!(count("1"), f64::from(asked), "every ask is in a sample");
    }

    // Property: a load run starts only when each of the four lookups answers: with all four, `Ok`; with one that fails,
    // whichever it is, the error names it and holds the text of ClickHouse. Source of truth: views that this test
    // makes under the names of the lookups, and the text that the failing one throws.
    fn a_lookup_that_fails_is_named(engine: &TempStack, admin: &Ch) {
        let reader = user(engine, admin, "lookups", "");
        admin.query("CREATE DATABASE bb").unwrap();
        let views = [
            ("event_by_id", "SELECT {id:String} AS x"),
            ("sightings_of", "SELECT {id:String} AS x"),
            ("presence_of", "SELECT {id:String} AS x, {at:String} AS y"),
            ("relay", "SELECT 7 AS relay_id"),
        ];
        let view = |name: &str, sql: &str| {
            admin
                .query(&format!("CREATE OR REPLACE VIEW bb.{name} AS {sql}"))
                .unwrap();
        };
        for (name, sql) in views {
            view(name, sql);
        }
        each_lookup_answers(&reader, 7).unwrap();
        for (name, sql) in views {
            view(
                name,
                &format!("{sql}, throwIf(1, 'no user of the map') AS e"),
            );
            let error = each_lookup_answers(&reader, 7).unwrap_err().to_string();
            assert!(error.starts_with(name), "{name}: {error}");
            assert!(error.contains("no user of the map"), "{name}: {error}");
            view(name, sql);
        }
    }

    // Property: the three cases above, on one engine. Each has a user of its own there; the first counts the queries of
    // every user, so it comes first.
    #[test]
    fn reads_run_as_reader_and_a_refused_one_runs_again() {
        let (engine, admin) = reader_engine();
        let mut cases = Cases::default();
        cases.run("clients_are_reader", || clients_are_reader(&engine, &admin));
        cases.run("a_read_refused_at_the_stop_runs", || {
            a_read_refused_at_the_stop_runs(&engine, &admin);
        });
        cases.run("a_lookup_that_fails_is_named", || {
            a_lookup_that_fails_is_named(&engine, &admin);
        });
    }
}

mod scale {
    use std::net::TcpStream;

    use bigbrotr_replay::loadtest::limits::{self, LIVE_SOCKETS, OTHER_SOCKETS, SLACK_US};
    use bigbrotr_replay::{Config, Rate, ServedLog, Server};
    use serde_json::json;
    use tokio_tungstenite::tungstenite::{self, Message};

    use super::fresh_name;

    fn ask(ws: &mut tungstenite::WebSocket<TcpStream>, sub: &str, limit: u32) {
        let req = json!(["REQ", sub, { "limit": limit }]).to_string();
        ws.send(Message::text(req)).unwrap();
        loop {
            if let Message::Text(t) = ws.read().unwrap()
                && t.as_str().contains("EOSE")
            {
                return;
            }
        }
    }

    fn line(server: &str, client: u32, what: &str, us: u64) -> String {
        format!("{server}:4000\t127.0.0.1:{client}\t{what}\t{us}\n")
    }

    /// One second in the µs of the connection log.
    const S: u64 = 1_000_000;

    /// `n` connections of `server`, each open from `at + gap × i` (µs), live or not, and open to the end of the log.
    fn opened(server: &str, n: u32, at: u64, gap: u64, live: bool) -> String {
        let mut log = String::new();
        for i in 0..n {
            let us = at + gap * u64::from(i);
            log.push_str(&line(server, 50_000 + i, "open", us));
            if live {
                log.push_str(&line(server, 50_000 + i, "live", us));
            }
        }
        log
    }

    // Property: the connection log of the replay server names each connection with its server and client address,
    // its open, its first live subscription and its close, and the check reads one live socket, one other socket and
    // two opens from it with no breach. A planted log over each limit of docs/spec/collect.md#limits (33 live
    // sockets, 17 other sockets, the 17th of them alive 45 ms, 5 opens in 800 ms or in 952 ms on one address)
    // fails the check by that limit alone; the limits themselves pass, and so do 5 opens a second apart or short of
    // a second by the measured slack (`SLACK_US`), one µs more is a breach; on an address of relays that never
    // answer only the opens count; a line the check cannot place is a breach. Source of truth: the two connections
    // the test made, and the lines it planted.
    #[test]
    fn address_limits_from_replay_log() {
        let dir = std::env::temp_dir().join(fresh_name());
        std::fs::create_dir_all(&dir).unwrap();
        let conns = dir.join("connections.log");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = ServedLog::create(&dir.join("served.log"))
            .unwrap()
            .with_connections(&conns)
            .unwrap();
        let server = rt
            .block_on(Server::spawn(Config {
                corpus: Vec::new(),
                relays: 2,
                rate: Rate::off(),
                hostile: Vec::new(),
                classes: Vec::new(),
                served_log: Some(log),
            }))
            .unwrap();
        for (relay, limit) in [(0, 0), (1, 10)] {
            let tcp = TcpStream::connect(server.addr(relay)).unwrap();
            let (mut ws, _) = tungstenite::client(server.url(relay), tcp).unwrap();
            ask(&mut ws, "s", limit);
            ws.close(None).unwrap();
            while ws.read().is_ok() {}
        }
        // The server logs a close when the task of the connection ends, after the client saw its close.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let text = loop {
            let text = std::fs::read_to_string(&conns).unwrap();
            if text.matches("\tclose\t").count() == 2 {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no close lines: {text}"
            );
            std::thread::yield_now();
        };
        std::fs::remove_dir_all(&dir).unwrap();
        let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(lines.len(), 5, "{text}");
        let of = |relay: usize| {
            let server = server.addr(relay).to_string();
            lines
                .iter()
                .filter(|l| l[0] == server)
                .map(|l| l[2])
                .collect::<Vec<_>>()
        };
        assert_eq!(of(0), ["open", "live", "close"]);
        assert_eq!(of(1), ["open", "close"]);
        assert!(
            lines
                .iter()
                .all(|l| l[1].parse::<std::net::SocketAddr>().is_ok())
        );
        // Each connection counts at its open, however short it lived: one live socket, one other socket, two opens.
        let checked = limits::check(&text, &[]);
        assert_eq!(
            (checked.live_max, checked.other_max, checked.opens_max),
            (1, 1, 2),
            "{checked:?}"
        );
        assert!(checked.breaches.is_empty(), "{:?}", checked.breaches);

        let at = 1_800_000_000_000_000;
        let cap = |n: usize| u32::try_from(n).unwrap();
        // Opens one second apart, so only the socket limits are reached.
        for (live, limit, cap_n) in [
            (true, "live sockets", LIVE_SOCKETS),
            (false, "other sockets", OTHER_SOCKETS),
        ] {
            let checked = limits::check(&opened("127.0.2.9", cap(cap_n) + 1, at, S, live), &[]);
            assert_eq!(checked.breaches.len(), 1, "{:?}", checked.breaches);
            assert!(
                checked.breaches[0].contains(limit),
                "{:?}",
                checked.breaches
            );
            let max = if live {
                checked.live_max
            } else {
                checked.other_max
            };
            assert_eq!(max, cap_n + 1);
            let at_cap = opened("127.0.2.9", cap(cap_n), at, S, live);
            assert!(limits::check(&at_cap, &[]).breaches.is_empty());
        }
        // 16 other sockets open for minutes and a 17th that lives 45 ms: 17 at once.
        let mut short = opened("127.0.2.9", cap(OTHER_SOCKETS), at, S, false);
        short.push_str(&line("127.0.2.9", 61_000, "open", at + 20 * S));
        short.push_str(&line("127.0.2.9", 61_000, "close", at + 20 * S + 45_000));
        let checked = limits::check(&short, &[]);
        assert_eq!(checked.other_max, OTHER_SOCKETS + 1);
        assert_eq!(checked.breaches.len(), 1, "{:?}", checked.breaches);
        // A socket that the server logs closed within the slack after the next open is the place given back.
        let mut handover = opened("127.0.2.9", cap(OTHER_SOCKETS), at, S, false);
        handover.push_str(&line("127.0.2.9", 50_000, "close", at + 20 * S + SLACK_US));
        handover.push_str(&line("127.0.2.9", 61_000, "open", at + 20 * S));
        let checked = limits::check(&handover, &[]);
        assert!(checked.breaches.is_empty(), "{:?}", checked.breaches);
        // 5 opens inside one second: 200 ms apart, and 238 ms apart (952 ms), each a breach; 5 opens one second
        // apart, or whose span is shorter than a second by less than the slack, are not.
        for gap in [200_000, 238_000] {
            let checked = limits::check(&opened("127.0.2.9", 5, at, gap, false), &[]);
            assert_eq!(checked.breaches.len(), 1, "{gap}: {:?}", checked.breaches);
            assert!(
                checked.breaches[0].contains("5 opens"),
                "{:?}",
                checked.breaches
            );
        }
        for gap in [S, (S - SLACK_US) / 4] {
            let checked = limits::check(&opened("127.0.2.9", 5, at, gap, false), &[]);
            assert!(checked.breaches.is_empty(), "{gap}: {:?}", checked.breaches);
        }
        let checked = limits::check(
            &opened("127.0.2.9", 5, at, (S - SLACK_US) / 4 - 1, false),
            &[],
        );
        assert_eq!(checked.breaches.len(), 1, "{:?}", checked.breaches);
        // On an address of relays that never answer only the opens count: 40 sockets at once are no breach there.
        let quiet: std::net::IpAddr = "127.0.2.9".parse().unwrap();
        let many = opened("127.0.2.9", 40, at, S, false);
        assert!(limits::check(&many, &[quiet]).breaches.is_empty());
        assert_eq!(limits::check(&many, &[]).breaches.len(), 1);
        let burst = opened("127.0.2.9", 5, at, 200_000, false);
        assert_eq!(limits::check(&burst, &[quiet]).breaches.len(), 1);
        // Two addresses at the cap each are no breach: the limits are per address.
        let two = opened("127.0.2.9", cap(LIVE_SOCKETS), at, S, true)
            + &opened("127.0.2.10", cap(LIVE_SOCKETS), at, S, true);
        assert!(limits::check(&two, &[]).breaches.is_empty());
        // A close frees its place: 40 live sockets one after the other never hold more than one.
        let mut serial = String::new();
        for i in 0..40u64 {
            let us = at + 2 * S * i;
            serial.push_str(&line("127.0.2.9", 60_000, "open", us));
            serial.push_str(&line("127.0.2.9", 60_000, "live", us));
            serial.push_str(&line("127.0.2.9", 60_000, "close", us + S));
        }
        assert_eq!(limits::check(&serial, &[]).live_max, 1);
        // Lines the check cannot place: a close with no open, a cut line.
        let mut bad = line("127.0.2.9", 1, "close", at);
        bad.push_str("127.0.2.9:4000\t127.0.0.1:2\topen\n");
        let checked = limits::check(&bad, &[]);
        assert_eq!(checked.breaches.len(), 2, "{:?}", checked.breaches);
    }
}

/// The start of the stack while tools/longrun pauses its containers for a full gate (#1710).
mod start {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use bigbrotr_replay::cases::Cases;

    use super::{TempContainer, TempStack, docker, fresh_name, now_ms, stack, temp_stack};

    /// The four services of tests/load/compose.yaml with their order, each a shell in the PostgreSQL 18 image of
    /// compose.yaml, on the folder of the test (`/shared`). An engine is healthy once the test writes its file;
    /// `migrate` exits with 1 when it runs before both files are there, else it writes `migrated` and exits with
    /// `MIGRATE_EXIT`; `collect` exits with 1 when it runs before `migrated` is there, and is healthy once the test
    /// writes `collect`, after at most `COLLECT_RETRIES` failed checks.
    const ORDERED: &str = r#"x-step: &step
  image: postgres:18
  entrypoint: ["sh", "-c"]
  command: ["trap 'exit 0' TERM; sleep infinity & wait"]
  volumes: ["${BB_LOAD_DIR:?}:/shared"]
services:
  clickhouse:
    <<: *step
    healthcheck: {test: ["CMD", "test", "-e", "/shared/clickhouse"], interval: 1s, retries: 600}
  postgres:
    <<: *step
    healthcheck: {test: ["CMD", "test", "-e", "/shared/postgres"], interval: 1s, retries: 600}
  migrate:
    <<: *step
    command: ["test -e /shared/clickhouse && test -e /shared/postgres && touch /shared/migrated && exit ${MIGRATE_EXIT:-0}"]
    restart: "no"
    depends_on:
      clickhouse: {condition: service_healthy}
      postgres: {condition: service_healthy}
  collect:
    <<: *step
    command: ["test -e /shared/migrated && { trap 'exit 0' TERM; sleep infinity & wait; }"]
    healthcheck:
      test: ["CMD", "test", "-e", "/shared/collect"]
      interval: 1s
      retries: ${COLLECT_RETRIES:-600}
    depends_on:
      migrate: {condition: service_completed_successfully}
"#;

    /// The failed checks that the error of gates/wait-healthy names. It names the failing streak that it read, not the
    /// retries: Docker runs the next check one interval later, and on a busy host the next read of the state can come
    /// after it. Seen on a hosted runner: "3 checks failed in a row" at retries 2 (#1958).
    fn failed_checks(err: &str) -> u32 {
        err.split_once(" checks failed in a row")
            .and_then(|(before, _)| before.rsplit(' ').next()?.parse().ok())
            .unwrap_or_else(|| panic!("no failed checks named: {err}"))
    }

    /// Writes the file `name` into the folder that every service sees as `/shared`.
    fn mark(t: &TempStack, name: &str) {
        std::fs::write(t.dir.join(name), b"").unwrap();
    }

    /// The ids of the running containers of `services`, once each of them runs; 300 s is the hang guard.
    fn running(t: &TempStack, services: &[&str]) -> Vec<String> {
        let guard = Instant::now() + Duration::from_secs(300);
        loop {
            let ids = t
                .stack
                .run(&[&["ps", "-q", "--status", "running"], services].concat())
                .unwrap();
            let ids: Vec<String> = ids.split_whitespace().map(str::to_owned).collect();
            if ids.len() == services.len() {
                return ids;
            }
            assert!(Instant::now() < guard, "{services:?} not running: {ids:?}");
        }
    }

    /// `State.Status`, `State.Health.Status` and `State.Health.FailingStreak` of the container `id`.
    fn state(id: &str) -> String {
        docker(&[
            "inspect",
            "-f",
            "{{.State.Status}} {{.State.Health.Status}} {{.State.Health.FailingStreak}}",
            id,
        ])
    }

    /// Returns after Docker ran three failed health checks, 1 s apart, in a container of its own: a span of time
    /// that Docker counts itself, longer than one poll of gates/wait-healthy (1 s) or of `up --wait`. The event
    /// stream starts before the container, so the event cannot pass before the read; its `--until` of 120 s is the
    /// hang guard.
    fn three_checks(t: &TempStack) {
        let name = format!("{}_clock", t.dir.file_name().unwrap().to_string_lossy());
        let since = now_ms();
        let at = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
        let _clock = TempContainer(name.clone());
        docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "--health-cmd",
            "false",
            "--health-interval",
            "1s",
            "--health-retries",
            "3",
            "postgres:18",
            "sleep",
            "infinity",
        ]);
        let mut stream = std::process::Command::new("docker")
            .args([
                "events",
                "--since",
                &at(since),
                "--until",
                &at(since + 120_000),
            ])
            .args([
                "--filter",
                &format!("container={name}"),
                "--filter",
                "event=health_status",
            ])
            .args(["--format", "{{.Action}}"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let lines = std::io::BufRead::lines(std::io::BufReader::new(stream.stdout.take().unwrap()));
        let unhealthy = lines
            .map_while(Result::ok)
            .any(|l| l == "health_status: unhealthy");
        let _ = stream.kill();
        let _ = stream.wait();
        assert!(unhealthy, "no unhealthy mark of {name} in 120 s");
    }

    // Property: a pause of the engines while the stack starts does not end the start: the start waits while they are
    // paused (Docker marks them unhealthy at once, with fewer failed checks than their retries, the mark that ended
    // `up --wait` in #1710), and then starts the services in their order: migrate after both engines are healthy,
    // collect after migrate exited with 0, then until collect is healthy. Source of truth: the state that `docker
    // inspect` reports, and the files that the services write and test in the folder of the test.
    #[test]
    fn the_start_waits_through_a_pause_of_the_engines() {
        let t = temp_stack(ORDERED);
        let s = t.stack.clone();
        let started = std::thread::spawn(move || s.start_all());
        let engines = running(&t, &["clickhouse", "postgres"]);
        docker(
            &[
                &["pause"],
                engines
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
            ]
            .concat(),
        );
        // Unhealthy at once, while the failed checks are far below the 600 retries of the compose file.
        for id in &engines {
            let state = state(id);
            let streak: u32 = state
                .strip_prefix("paused unhealthy ")
                .unwrap()
                .parse()
                .unwrap();
            assert!(streak < 600, "{state}");
        }
        three_checks(&t);
        assert!(
            !started.is_finished(),
            "the start ended while the engines were paused: {:?}",
            started.join()
        );
        for name in ["clickhouse", "postgres", "collect"] {
            mark(&t, name);
        }
        docker(
            &[
                &["unpause"],
                engines
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
            ]
            .concat(),
        );
        started.join().unwrap().unwrap();
        assert!(t.dir.join("migrated").exists());
        let migrate = t.stack.run(&["ps", "-a", "-q", "migrate"]).unwrap();
        assert_eq!(
            docker(&[
                "inspect",
                "-f",
                "{{.State.Status}} {{.State.ExitCode}}",
                migrate.trim()
            ]),
            "exited 0"
        );
        let collect = t.stack.run(&["ps", "-q", "collect"]).unwrap();
        assert_eq!(state(collect.trim()), "running healthy 0");
    }

    // Property: the start ends with an error, and no later step runs, when migrate exits with another code than 0
    // (collect then has no container), and when collect fails its own health checks `retries` times in a row (the
    // error names the failed checks that ended it: at least the retries, and fewer than the 600 of the compose file
    // when `COLLECT_RETRIES` is not set). Source of truth: the exit code that the compose file gives migrate, the
    // containers that `docker compose ps` lists, and the retries of the health check as `docker inspect` reports them.
    #[test]
    fn the_start_ends_on_a_failed_migrate_and_on_failed_checks() {
        let mut t = temp_stack(ORDERED);
        mark(&t, "clickhouse");
        mark(&t, "postgres");
        t.stack.set_env("MIGRATE_EXIT", "3".to_owned());
        let err = t.stack.start_all().unwrap_err().to_string();
        assert!(
            err.contains("migrate did not exit with 0: exit status: 3"),
            "{err}"
        );
        assert_eq!(t.stack.run(&["ps", "-a", "-q", "collect"]).unwrap(), "");

        t.stack.set_env("MIGRATE_EXIT", "0".to_owned());
        t.stack.set_env("COLLECT_RETRIES", "2".to_owned());
        let err = t.stack.start_all().unwrap_err().to_string();
        let streak = failed_checks(&err);
        let collect = t.stack.run(&["ps", "-a", "-q", "collect"]).unwrap();
        let retries: u32 = docker(&[
            "inspect",
            "-f",
            "{{.Config.Healthcheck.Retries}}",
            collect.trim(),
        ])
        .parse()
        .unwrap();
        assert_eq!(retries, 2);
        assert!((retries..600).contains(&streak), "{err}");
    }

    // Property: the exit code of a service whose container exited before the wait began is the code of that
    // container, not an error: the start reads migrate however fast it ends (#1761: `compose wait` of Compose 5.1.3,
    // on the hosted runner, failed with 1 on a container that no longer ran). A service with no container is an
    // error, not a wait. Source of truth: the exit code that the compose file gives migrate, as `docker inspect`
    // reports it before the wait, and the containers that `docker compose ps` lists.
    #[test]
    fn the_exit_code_of_a_service_that_exited_before_the_wait() {
        let mut t = temp_stack(ORDERED);
        mark(&t, "clickhouse");
        mark(&t, "postgres");
        t.stack.set_env("MIGRATE_EXIT", "3".to_owned());
        t.stack.start(&["clickhouse", "postgres"]).unwrap();
        t.stack.run(&["up", "-d", "--no-deps", "migrate"]).unwrap();
        let id = t.stack.run(&["ps", "-a", "-q", "migrate"]).unwrap();
        let guard = Instant::now() + Duration::from_secs(300);
        while docker(&[
            "inspect",
            "-f",
            "{{.State.Status}} {{.State.ExitCode}}",
            id.trim(),
        ]) != "exited 3"
        {
            assert!(Instant::now() < guard, "migrate did not exit in 300 s");
        }
        // Only `ps -a` lists it now: the listing in which `compose wait` of Compose 5.1.3 found no container.
        assert_eq!(t.stack.run(&["ps", "-q", "migrate"]).unwrap(), "");
        assert_eq!(t.stack.exit_code("migrate").unwrap(), 3);

        let err = t.stack.exit_code("collect").unwrap_err().to_string();
        assert_eq!(err, "docker compose ps: no container of collect");
    }

    // Property: an exec into a container that a pause holds runs once the container runs again, and not before: the
    // daemon refuses it while the pause lasts, and nothing of it runs then. An exec that fails for any other reason
    // ends at once with its error. The exit code of a service waits through the same pause, and comes once the
    // container ends after it. Source of truth: the file that the exec writes, and its exit code; the 137 (128 +
    // SIGKILL) of a container that `docker compose kill` ends; Docker's own count of failed checks for the span of the
    // pause.
    #[test]
    fn an_exec_and_an_exit_code_wait_through_a_pause() {
        let t = temp_stack(ORDERED);
        mark(&t, "postgres");
        t.stack.start(&["postgres"]).unwrap();
        let id = running(&t, &["postgres"]).remove(0);
        docker(&["pause", &id]);
        let s = t.stack.clone();
        let exec =
            std::thread::spawn(move || s.run(&["exec", "-T", "postgres", "touch", "/shared/exec"]));
        let s = t.stack.clone();
        let code = std::thread::spawn(move || s.exit_code("postgres"));
        three_checks(&t);
        let mut cases = Cases::default();
        cases.run("the pause holds the exec", || {
            assert!(!exec.is_finished());
            assert!(!t.dir.join("exec").exists());
        });
        cases.run("the pause holds the exit code", || {
            assert!(!code.is_finished());
        });
        docker(&["unpause", &id]);
        cases.run("the exec runs after the pause", || {
            exec.join().unwrap().unwrap();
            assert!(t.dir.join("exec").exists());
        });
        cases.run("an exec that fails ends with its error", || {
            let err = t
                .stack
                .run(&["exec", "-T", "postgres", "false"])
                .unwrap_err()
                .to_string();
            assert!(
                err.starts_with("docker compose exec -T postgres false"),
                "{err}"
            );
        });
        t.stack.run(&["kill", "-s", "KILL", "postgres"]).unwrap();
        cases.run("the exit code comes after the pause", || {
            assert_eq!(code.join().unwrap().unwrap(), 137);
        });
    }

    /// The service `postgres` of tests/load/compose.yaml as a shell, with every health setting of that file but its
    /// test: the check counts its own tries in the container and passes from the fifth. So its first start fails 4
    /// checks in a row, as initdb under a busy disk did (#1954), at a scale of seconds.
    const SLOW_ENGINE: &str = r#"services:
  postgres:
    entrypoint: ["sh", "-c"]
    command: ["trap 'exit 0' TERM; sleep infinity & wait"]
    healthcheck:
      test: ["CMD-SHELL", "echo >> /tmp/tries; [ $$(wc -l < /tmp/tries) -gt 4 ]"]
"#;

    /// tests/load/compose.yaml, then each of `overrides`, in a Compose project and folder of the test.
    fn load_stack(overrides: &[&str]) -> TempStack {
        let name = fresh_name();
        let dir = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut stack = stack::Stack::prepare(
            &root.join("tests/load/compose.yaml"),
            &dir,
            &[],
            &[],
            "24GB",
            0.0,
        )
        .unwrap()
        .in_project(&name);
        for (i, text) in overrides.iter().enumerate() {
            let file = dir.join(format!("override-{i}.yaml"));
            std::fs::write(&file, text).unwrap();
            stack = stack.and_file(&file);
        }
        TempStack { stack, dir }
    }

    // Property: the failed checks of each engine of tests/load/compose.yaml span at least the start budget of the
    // harness, 600 s of unpaused time (START_SECS, the WAIT_SECS that `Stack::start` gives gates/wait-healthy): the
    // retries times the interval, as the harness sets them. With the 60 retries of 2 s before #1954, 60 failed checks
    // ended a slow first start after about 120 s. Source of truth: the file as `docker compose config` resolves it
    // with the variables of `Stack::prepare`, and the 600 s of the harness.
    #[test]
    fn the_checks_of_the_engines_span_the_start_budget() {
        let t = load_stack(&[]);
        let doc: serde_json::Value =
            serde_json::from_str(&t.stack.run(&["config", "--format", "json"]).unwrap()).unwrap();
        for engine in ["clickhouse", "postgres"] {
            let check = &doc["services"][engine]["healthcheck"];
            let interval: u64 = check["interval"]
                .as_str()
                .and_then(|i| i.strip_suffix('s'))
                .and_then(|i| i.parse().ok())
                .unwrap_or_else(|| panic!("{engine}: interval {}", check["interval"]));
            let retries = check["retries"].as_u64().unwrap();
            assert!(
                retries * interval >= 600,
                "{engine}: {retries} retries of {interval} s"
            );
        }
    }

    // Property: a pause right after `up -d` does not shorten the budget of a start: a paused engine runs no check and
    // keeps its failing streak (Docker marks it unhealthy at once), so the engine that fails 4 checks and then passes
    // starts with a budget of 5 retries, a pause of more than one interval in its start included. With a start
    // period in place of the retries (the head of round 1 of #1972) the same input ended with "2 checks failed in a
    // row": after an unpause Docker counts each failed check of the start period. A budget of 2 retries ends the
    // start of the same engine from its second failed check on, before its fifth check passes (restricted: the budget
    // holds), and an engine that exits ends it at once (hostile: no wait of the whole budget for a dead engine).
    // Source of truth: the tries that the check counts in its container, the failing streak and state that `docker
    // inspect` reports, and Docker's own count of failed checks for the span of the pause. The three starts, each on a
    // stack of its own, run at once: nearly all of the time is the 2 s between two checks.
    #[test]
    fn a_slow_first_start_of_an_engine_holds_through_a_pause() {
        let starts: [(&'static str, fn()); 3] = [
            ("a_pause_keeps_the_budget", a_pause_keeps_the_budget),
            ("the_budget_ends_a_start", the_budget_ends_a_start),
            ("a_dead_engine_ends_a_start", a_dead_engine_ends_a_start),
        ];
        // The name of a thread stands before the message of its panic.
        let at_once = starts.map(|(name, start)| {
            let thread = std::thread::Builder::new().name(name.to_owned());
            (name, thread.spawn(start).unwrap())
        });
        let mut cases = Cases::default();
        for (name, start) in at_once {
            cases.run(name, || start.join().unwrap());
        }
    }

    fn a_pause_keeps_the_budget() {
        let mut slow = load_stack(&[SLOW_ENGINE]);
        slow.stack.set_env("BB_LOAD_START_RETRIES", "5".to_owned());
        let s = slow.stack.clone();
        let started = std::thread::spawn(move || s.start(&["postgres"]));
        let id = running(&slow, &["postgres"]).remove(0);
        docker(&["pause", &id]);
        let streak = |state: &str| -> u32 {
            state
                .strip_prefix("paused unhealthy ")
                .unwrap_or_else(|| panic!("{state}"))
                .parse()
                .unwrap()
        };
        let before = streak(&state(&id));
        three_checks(&slow);
        assert_eq!(streak(&state(&id)), before, "a check ran while paused");
        assert!(!started.is_finished(), "{:?}", started.join());
        docker(&["unpause", &id]);
        started.join().unwrap().unwrap();
        assert_eq!(state(&id), "running healthy 0");
        let tries: u32 = docker(&["exec", &id, "sh", "-c", "wc -l < /tmp/tries"])
            .parse()
            .unwrap();
        assert!(tries >= 5, "{tries} tries");
    }

    fn the_budget_ends_a_start() {
        let mut counted = load_stack(&[SLOW_ENGINE]);
        counted
            .stack
            .set_env("BB_LOAD_START_RETRIES", "2".to_owned());
        let err = counted.stack.start(&["postgres"]).unwrap_err().to_string();
        // At least the 2 retries, and before the fifth check, which passes.
        assert!((2..5).contains(&failed_checks(&err)), "{err}");
    }

    fn a_dead_engine_ends_a_start() {
        let dead = load_stack(&[
            SLOW_ENGINE,
            "services:\n  postgres:\n    command: [\"exit 1\"]\n",
        ]);
        let err = dead.stack.start(&["postgres"]).unwrap_err().to_string();
        assert!(err.contains("is exited"), "{err}");
    }
}

/// The tests of load test row 3 (docs/spec/code.md#load-row3) outside a run.
mod row3_kit {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// One event of a fixture: `(id, created_at, kind, relays)`.
    pub(super) type Row<'a> = (u8, i64, u16, &'a [&'a str]);

    /// A corpus fixture made by DuckDB: `events/<file>.parquet` per entry of `files`, each row `(id, created_at,
    /// kind, relays)` with the corpus columns; `None` when DuckDB is missing on hosted CI, which has none.
    pub(super) fn corpus(files: &[(&str, &[Row])]) -> Option<PathBuf> {
        if Command::new("duckdb").arg("--version").output().is_err() {
            assert!(std::env::var_os("CI").is_some(), "duckdb is missing");
            eprintln!("duckdb is missing on hosted CI: the export is not tested here");
            return None;
        }
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(super::fresh_name());
        std::fs::create_dir_all(dir.join("events")).unwrap();
        for (name, rows) in files {
            let values: Vec<String> = rows
                .iter()
                .map(|(id, at, kind, relays)| {
                    let seen: Vec<String> = relays
                        .iter()
                        .map(|r| format!("{{'relay': '{r}', 'seen_at': 1}}"))
                        .collect();
                    format!(
                        "({id}, {at}, {kind}, [{}]::STRUCT(relay VARCHAR, seen_at BIGINT)[])",
                        seen.join(", ")
                    )
                })
                .collect();
            let sql = format!(
                "COPY (SELECT unhex(repeat('0', 62) || printf('%02x', id)) AS id, unhex(repeat('7e', 32)) AS pubkey,
  ts::BIGINT AS created_at, kind::INTEGER AS kind, '[[\"t\", \"x\"]]' AS tags, 'c' AS content,
  unhex(repeat('5a', 64)) AS sig, seen AS seen_on FROM (VALUES {}) v(id, ts, kind, seen))
TO '{}' (FORMAT parquet)",
                values.join(", "),
                dir.join(format!("events/{name}.parquet")).display()
            );
            let status = Command::new("duckdb")
                .arg("-c")
                .arg(&sql)
                .stdout(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
        Some(dir)
    }

    /// The JSON of a fixture event as a frame carries it, written here, not by DuckDB.
    pub(super) fn json(id: u8, at: i64, kind: u16) -> String {
        format!(
            "{{\"id\":\"{}{id:02x}\",\"pubkey\":\"{}\",\"created_at\":{at},\"kind\":{kind},\"tags\":[[\"t\",\"x\"]],\
             \"content\":\"c\",\"sig\":\"{}\"}}",
            "0".repeat(62),
            "7e".repeat(32),
            "5a".repeat(64)
        )
    }
}

// Property: the history export of row 3 holds, after the newest `live` events (the live file), the events newest
// first down to the first whose least bytes, added up, reach the target, and no other; sorted by `created_at`, then
// `id`; with the relays ranked by sightings on the events of the files (then by name), an ephemeral kind and an
// event with no top relay left out. The cut falls inside one second, by id. A target above what the files hold, or
// more live events than they hold, stops the export with the bytes (the events) held and needed: the harness runs
// it before any `up`. Source of truth: the eight events of three files below and the rule of
// docs/spec/code.md#history-store, counted by hand: 64 B per pair of an even rank, the JSON per pair of an odd
// (`paged`) rank, the JSON once for an event with no odd rank.
#[test]
fn history_export_least_bytes() {
    use bigbrotr_replay::loadtest::row3;
    const DAY: i64 = 86_400;
    const T: i64 = 1_700_000_000;
    let (a, b, c, d, e) = ("wss://a/", "wss://b/", "wss://c/", "wss://d/", "wss://e/");
    // Ranks: a 6 sightings (0), b and c 3 each (b by name: 1, c: 2), d and e 1 each (d: 3; e is out of the top 4).
    let rows: [row3_kit::Row; 10] = [
        (1, T + 5 * DAY + 10, 1, &[a, b]),
        (2, T + 5 * DAY + 10, 1, &[a]),
        (3, T + 4 * DAY, 1, &[a, c]),
        (10, T + 4 * DAY + 1, 20001, &[a]),
        (4, T + 3 * DAY + 7, 1, &[b]),
        (5, T + 3 * DAY + 7, 1, &[a, b, c]),
        (6, T + 3 * DAY + 7, 1, &[c]),
        (7, T + 2 * DAY, 1, &[a, d]),
        (8, T + DAY, 1, &[a]),
        (9, T, 1, &[e]),
    ];
    let Some(dir) = row3_kit::corpus(&[("a", &rows[..3]), ("b", &rows[3..7]), ("c", &rows[7..])])
    else {
        return;
    };
    let j = u64::try_from(row3_kit::json(1, T + DAY, 1).len()).unwrap();
    // Newest first: 2 and 1 (one second, the higher id first) are live; then 3, then 6, 5, 4 (one second), 7, 8.
    let least = [
        (3, 128 + j),
        (6, 64 + j),
        (5, 128 + j),
        (4, j),
        (7, 64 + j),
        (8, 64 + j),
    ];
    let at = |id: u8| rows.iter().find(|r| r.0 == id).unwrap().1;
    let parted = |target: u64, live: u64, name: &str, part_bytes: u64| {
        let work = dir.join(name);
        std::fs::create_dir_all(&work).unwrap();
        row3::export(&dir, &work, live, target, 4, 524_288, 3, part_bytes)
    };
    let run =
        |target: u64, live: u64, name: &str| parted(target, live, name, row3::HISTORY_PART_BYTES);
    let lines = |path: &Path| -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    // The lines of each part of the history, in the order of the parts.
    let parts = |paths: &[std::path::PathBuf]| -> Vec<Vec<String>> {
        paths.iter().map(|p| lines(p)).collect()
    };
    let history = |paths: &[std::path::PathBuf]| -> Vec<String> { parts(paths).concat() };
    let line = |id: u8, ranks: &str| format!("{ranks}\t{}", row3_kit::json(id, at(id), 1));
    // Through 3 and 6, one byte short: 5 reaches it, 4 (the same second, a lower id) is left out.
    let target = least[0].1 + least[1].1 + 1;
    let got = run(target, 2, "inside-a-second").unwrap();
    let mut live = lines(&got.live);
    live.sort();
    let mut want = [line(1, "0,1"), line(2, "0")];
    want.sort();
    assert_eq!(live, want);
    assert_eq!(
        history(&got.history),
        [line(5, "0,1,2"), line(6, "2"), line(3, "0,2")]
    );
    assert_eq!(got.least_bytes, least[..3].iter().map(|l| l.1).sum::<u64>());
    // Exactly every history event: 8 is the first to reach it.
    let all: u64 = least.iter().map(|l| l.1).sum();
    let got = run(all, 2, "every").unwrap();
    assert_eq!(
        history(&got.history),
        [
            line(8, "0"),
            line(7, "0,3"),
            line(4, "1"),
            line(5, "0,1,2"),
            line(6, "2"),
            line(3, "0,2")
        ]
    );
    assert_eq!(got.least_bytes, all);
    // The five hours of the history fit one part of the default bytes.
    assert_eq!(got.history.len(), 1);
    // Restricted: a part of 1 B. Each hour is a part of its own, oldest first; the three events of one second stay
    // in one part over its bytes; the hour of the live cut, with no history event, is an empty last part.
    let got = parted(all, 2, "parts", 1).unwrap();
    assert_eq!(
        parts(&got.history),
        [
            vec![line(8, "0")],
            vec![line(7, "0,3")],
            vec![line(4, "1"), line(5, "0,1,2"), line(6, "2")],
            vec![line(3, "0,2")],
            vec![]
        ]
    );
    assert_eq!(got.least_bytes, all);
    // The staged history and the counts are gone; the parts and the live file are what is left.
    let mut left: Vec<String> = std::fs::read_dir(dir.join("parts"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with("duckdb.tmp"))
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "history-0.tsv",
            "history-1.tsv",
            "history-2.tsv",
            "history-3.tsv",
            "history-4.tsv",
            "live.tsv"
        ]
    );
    // Hostile: one byte more than the files hold, then more live events than they hold.
    let err = run(all + 1, 2, "above").unwrap_err().to_string();
    assert!(
        err.contains(&format!("hold {all} B of least bytes"))
            && err.contains(&format!("needs {} B", all + 1)),
        "{err}"
    );
    let err = run(1, 9, "live").unwrap_err().to_string();
    assert!(
        err.contains("hold 8 events") && err.contains("needs 9"),
        "{err}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: each cut of the history export counts an event in the day of its `created_at` (`created_at // 86400`,
// which rounds toward 0, so day 0 holds the seconds from -86,399 to 86,399), also at the first and the last second of
// a day, at `created_at` 0 (the least of the test corpus) and below 0: the cuts read one day, then one second, as a
// range on `created_at` (#2022). The history for the least bytes of the k newest history events is those events, and
// the live events are the newest ones before them: one live event leaves the other event of its second to the
// history, and three live events cross a day edge. Source of truth: the fixture below, one relay of rank 0 (64 B per
// pair and the JSON once), counted by hand.
#[test]
fn history_export_cuts_at_day_edges() {
    use bigbrotr_replay::loadtest::row3;
    const DAY: i64 = 86_400;
    let a: &[&str] = &["wss://a/"];
    // Newest first: two events of the first second of day 2 (the higher id first), the edges of day 1, then day 0
    // (its newest second, 0, -1 and its oldest second) and the edges of day -1.
    let rows: [row3_kit::Row; 10] = [
        (10, 2 * DAY, 1, a),
        (1, 2 * DAY, 1, a),
        (2, 2 * DAY - 1, 1, a),
        (3, DAY, 1, a),
        (4, DAY - 1, 1, a),
        (5, 0, 1, a),
        (6, -1, 1, a),
        (7, 1 - DAY, 1, a),
        (8, -DAY, 1, a),
        (9, 1 - 2 * DAY, 1, a),
    ];
    let Some(dir) = row3_kit::corpus(&[("a", &rows[..5]), ("b", &rows[5..])]) else {
        return;
    };
    // The JSON length follows the digits of `created_at`, so each event counts its own least bytes.
    let least = |r: &row3_kit::Row| 64 + u64::try_from(row3_kit::json(r.0, r.1, 1).len()).unwrap();
    let line = |r: &row3_kit::Row| format!("0\t{}", row3_kit::json(r.0, r.1, 1));
    let lines = |p: &Path| -> Vec<String> {
        std::fs::read_to_string(p)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    for (live, k) in (1..=9)
        .map(|k| (1, k))
        .chain([(2, 1), (2, 8), (3, 1), (3, 7)])
    {
        let history = &rows[live..live + k];
        let target: u64 = history.iter().map(least).sum();
        let work = dir.join(format!("live{live}-k{k}"));
        std::fs::create_dir_all(&work).unwrap();
        let got = row3::export(
            &dir,
            &work,
            u64::try_from(live).unwrap(),
            target,
            4,
            524_288,
            2,
            row3::HISTORY_PART_BYTES,
        )
        .unwrap();
        let got_history: Vec<String> = got.history.iter().flat_map(|p| lines(p)).collect();
        let want: Vec<String> = history.iter().rev().map(line).collect();
        assert_eq!(got_history, want, "live {live}, {k} events of history");
        let mut got_live = lines(&got.live);
        got_live.sort();
        let mut want_live: Vec<String> = rows[..live].iter().map(line).collect();
        want_live.sort();
        assert_eq!(got_live, want_live, "live {live}, {k} events of history");
        assert_eq!(
            got.least_bytes, target,
            "live {live}, {k} events of history"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// Property: the layout of the fed relays of row 3 gives min(relays, 12 × addresses) × 18 / 60 × 500 × the mean JSON,
// plus the NIP-77 id bytes over the seconds of the measure; 1,984 relays on 62 addresses carry 20 MB/s, and 20
// relays on one address are refused at 5 MB/s with the MB/s they give. Source of truth: the formula and the two cases
// of docs/spec/code.md#load-row3, computed here.
#[test]
fn row3_capacity() {
    use bigbrotr_replay::loadtest::row3;
    let ids: u64 = 8_580_000_000; // 2.6 MB/s over 3,300 s
    let full = row3::capacity(1984, 62, 1167.0, ids, 3300);
    let want = 744.0 * 18.0 / 60.0 * 500.0 * 1167.0 + 2.6e6;
    assert!((full - want).abs() < 1.0, "{full} {want}");
    assert!((full / 1e6 - 132.8).abs() < 0.1, "{full}");
    row3::check_capacity(full, 20_000_000).unwrap();
    let ids: u64 = 990_000_000; // 0.3 MB/s
    let small = row3::capacity(20, 1, 1167.0, ids, 3300);
    let want = 12.0 * 18.0 / 60.0 * 500.0 * 1167.0 + 0.3e6;
    assert!((small - want).abs() < 1.0, "{small} {want}");
    let err = row3::check_capacity(small, 5_000_000).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    let text = err.to_string();
    assert!(text.contains(&format!("{:.1} MB/s", want / 1e6)), "{text}");
    assert!(text.contains("5.25 MB/s"), "{text}");
    // At the limit: 1.05 × the bandwidth passes.
    row3::check_capacity(5_250_000.0, 5_000_000).unwrap();
}

// Property (race): the clock of row 3 starts at the first history request of a fed relay: a live subscription
// (`limit` 0), a `REQ` with `since` and `limit` 0, a `REQ` with a `limit` and no window, a fetch by `ids` and a NIP-11
// GET start nothing, also while live copies arrive; the first `REQ` with `since` and a `limit` above 0 starts it, at
// an instant between its send and its `EOSE`, while live copies stream from another thread, and a later request does
// not move it; on a `paged` relay a refused `COUNT` starts it, on a NIP-77 relay a `NEG-OPEN`. Source of truth: the
// frames that the relays answered, read by tungstenite, and the instants around them.
#[test]
fn row3_clock_starts_at_history() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use bigbrotr_replay::{Class, Config, History, Nip77, Rate, Server};
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;

    let held: Vec<_> = (0..6)
        .map(|n| row0::event(n, row0::T + u64::from(n), 1))
        .collect();
    let on: Vec<(&bigbrotr_core::Event, &[u16])> =
        held.iter().map(|e| (e, &[0u16, 1, 2][..])).collect();
    let store = row0::TempStore::new(&on, 3);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let config = Config {
        corpus: Vec::new(),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            Class::Nip77(Nip77::default()),
            Class::Paged,
            Class::Nip77(Nip77::default()),
        ],
        served_log: None,
    };
    let history = History {
        store: Arc::clone(&store.store),
        first: 0,
    };
    let server = rt
        .block_on(Server::spawn_history_on(
            Ipv4Addr::LOCALHOST,
            config,
            history,
        ))
        .unwrap();
    let live: Vec<_> = (0..400)
        .map(|n| row0::event(1000 + n, row0::T + 100, 1))
        .collect();
    let mut ws = row0::connect(&server, 0);
    let since = row0::T;
    // A live subscription, then requests that ask no window or no event.
    assert!(row0::events(&mut ws, &json!(["REQ", "live", {"limit": 0}])).is_empty());
    assert_eq!(
        row0::events(&mut ws, &json!(["REQ", "w0", {"since": since, "limit": 0}])).len(),
        0
    );
    assert_eq!(
        row0::events(&mut ws, &json!(["REQ", "nolimit", {"limit": 2}])).len(),
        2
    );
    let id = row0::hex(&held[0].id.0);
    assert_eq!(
        row0::events(&mut ws, &json!(["REQ", "ids", {"ids": [id]}])).len(),
        1
    );
    let mut tcp = TcpStream::connect(server.addr(0)).unwrap();
    tcp.write_all(
        b"GET / HTTP/1.1\r\nHost: r\r\nAccept: application/nostr+json\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let mut answer = String::new();
    tcp.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1"), "{answer}");
    // Live copies on the live subscription.
    for e in &live[..50] {
        server.publish(0, e.clone());
    }
    for _ in 0..50 {
        let msg = row0::recv(&mut ws);
        assert_eq!(msg[0], "EVENT", "{msg}");
    }
    for r in 0..3 {
        assert_eq!(server.history_started(r), None, "relay {r}");
    }
    // The first history request while copies stream.
    let streaming = AtomicBool::new(true);
    std::thread::scope(|s| {
        s.spawn(|| {
            for e in live[50..].iter().cycle() {
                if !streaming.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                server.publish(0, e.clone());
            }
        });
        let before = Instant::now();
        ws.send(Message::text(
            json!(["REQ", "h", {"since": since, "limit": 1}]).to_string(),
        ))
        .unwrap();
        loop {
            let msg = row0::recv(&mut ws);
            if msg[0] == "EOSE" && msg[1] == "h" {
                break;
            }
        }
        let after = Instant::now();
        streaming.store(false, std::sync::atomic::Ordering::Relaxed);
        let started = server.history_started(0).unwrap();
        assert!(before <= started && started <= after);
    });
    let started = server.history_started(0);
    let mut again = row0::connect(&server, 0);
    assert_eq!(
        row0::events(
            &mut again,
            &json!(["REQ", "h2", {"until": row0::T + 9, "limit": 3}])
        )
        .len(),
        3
    );
    assert_eq!(server.history_started(0), started);
    // A refused COUNT of a paged relay; a NEG-OPEN of a NIP-77 relay.
    let mut paged = row0::connect(&server, 1);
    paged
        .send(Message::text(json!(["COUNT", "c", {}]).to_string()))
        .unwrap();
    assert_eq!(row0::recv(&mut paged)[0], "CLOSED");
    assert!(server.history_started(1).is_some());
    assert_eq!(server.history_started(2), None);
    let mut neg = row0::connect(&server, 2);
    neg.send(Message::text(
        json!(["NEG-OPEN", "n", {}, "6100"]).to_string(),
    ))
    .unwrap();
    let _ = row0::recv(&mut neg);
    assert!(server.history_started(2).is_some());
}

// Property: the served log names the copy of step 3 of the probe of collect (`until` and `limit` 1, nothing else)
// `probe`, of which collect writes no copy, and every other `REQ` answer `req`, also one that adds `kinds` to that
// filter (hostile). After `close_history` a relay with a history store refuses each new history request (a `REQ` of
// which one filter has `since` and a `limit` above 0, beside an `ids` filter too; a `COUNT`; a `NEG-OPEN`) and still
// answers the reconciliation that was open before (race), a fetch by `ids` and a live subscription (`limit` 0) with
// its live copies (restricted: only history closes). Source of truth: the frames on the sockets and the lines of the
// served log.
#[test]
fn row3_history_closes() {
    use std::net::Ipv4Addr;
    use std::sync::Arc;

    use bigbrotr_replay::{Class, Config, History, Nip77, Rate, ServedLog, Server};
    use negentropy::{Negentropy, NegentropyStorageVector};
    use tokio_tungstenite::tungstenite::Message;

    let held: Vec<_> = (0..6)
        .map(|n| row0::event(n, row0::T + u64::from(n), 1))
        .collect();
    let on: Vec<(&bigbrotr_core::Event, &[u16])> =
        held.iter().map(|e| (e, &[0u16, 1][..])).collect();
    let store = row0::TempStore::new(&on, 2);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let config = Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![Class::Nip77(Nip77::default()), Class::Paged],
        served_log: Some(ServedLog::create(&store.dir.join("served.log")).unwrap()),
    };
    let history = History {
        store: Arc::clone(&store.store),
        first: 0,
    };
    let server = rt
        .block_on(Server::spawn_history_on(
            Ipv4Addr::LOCALHOST,
            config,
            history,
        ))
        .unwrap();
    let mut paged = row0::connect(&server, 1);
    for (sub, filter, method) in [
        ("probe", json!({"until": row0::T + 9, "limit": 1}), "probe"),
        (
            "kinds",
            json!({"until": row0::T + 9, "limit": 1, "kinds": [1]}),
            "req",
        ),
        (
            "page",
            json!({"since": row0::T, "until": row0::T + 9, "limit": 1}),
            "req",
        ),
    ] {
        assert_eq!(
            row0::events(&mut paged, &json!(["REQ", sub, filter])).len(),
            1
        );
        let log = std::fs::read_to_string(store.dir.join("served.log")).unwrap();
        assert_eq!(
            log.lines().last().unwrap().split('\t').nth(2),
            Some(method),
            "{sub}: {log}"
        );
    }
    let mut set = NegentropyStorageVector::new();
    set.seal().unwrap();
    let init = row0::hex(&Negentropy::owned(set, 0).unwrap().initiate().unwrap());
    let mut neg = row0::connect(&server, 0);
    neg.send(Message::text(
        json!(["NEG-OPEN", "open", {}, init]).to_string(),
    ))
    .unwrap();
    assert_eq!(row0::recv(&mut neg)[0], "NEG-MSG");
    let mut ws = row0::connect(&server, 1);
    assert!(row0::events(&mut ws, &json!(["REQ", "live", {"limit": 0}])).is_empty());
    server.close_history();
    let refused = |ws: &mut _, msg: serde_json::Value, kind: &str| {
        let sub = msg[1].as_str().unwrap().to_owned();
        tungstenite_send(ws, &msg);
        let answer = row0::recv(ws);
        assert_eq!(
            (answer[0].as_str(), answer[1].as_str()),
            (Some(kind), Some(sub.as_str())),
            "{answer}"
        );
        assert!(
            answer[2].as_str().unwrap().starts_with("blocked: "),
            "{answer}"
        );
    };
    let id = row0::hex(&held[0].id.0);
    refused(
        &mut ws,
        json!(["REQ", "page", {"since": row0::T, "limit": 2}]),
        "CLOSED",
    );
    refused(
        &mut ws,
        json!(["REQ", "mixed", {"ids": [id]}, {"until": row0::T + 9, "limit": 1}]),
        "CLOSED",
    );
    refused(&mut neg, json!(["COUNT", "c", {}]), "CLOSED");
    refused(&mut neg, json!(["NEG-OPEN", "new", {}, init]), "NEG-ERR");
    tungstenite_send(&mut neg, &json!(["NEG-MSG", "open", init]));
    assert_eq!(row0::recv(&mut neg)[0], "NEG-MSG");
    assert_eq!(
        row0::events(&mut ws, &json!(["REQ", "ids", {"ids": [id]}])).len(),
        1
    );
    assert!(row0::events(&mut ws, &json!(["REQ", "live2", {"limit": 0}])).is_empty());
    server.publish(1, row0::event(99, row0::T + 100, 1));
    let copy = row0::recv(&mut ws);
    assert_eq!(copy[0], "EVENT", "{copy}");
}

fn tungstenite_send(
    ws: &mut tokio_tungstenite::tungstenite::WebSocket<std::net::TcpStream>,
    msg: &serde_json::Value,
) {
    ws.send(tokio_tungstenite::tungstenite::Message::text(
        msg.to_string(),
    ))
    .unwrap();
}

// Property: the seven measures of row 3 come from their series by the rules of docs/spec/code.md#load-row3:
// `history_mb_s` is the rise of `bb_net_received_bytes_total` of every method but `live` from the end of the settle
// time to the end of the row over those seconds (a jump inside the settle time and every live byte left out);
// `credit_spread` is the largest |tick − median| ÷ median of the 10 s ticks after the settle time
// (docs/spec/flow.md#credit-settles); `collector_memory_last_first` the mean of the last 10 min over the first;
// `inserts_delayed` and `inserts_rejected` the rises of their counters, not their values. Source of truth: the series
// written here and their values computed by hand.
#[test]
fn row3_measures() {
    use bigbrotr_replay::loadtest::row3;
    const S: u64 = 1_800_000_000_000;
    const END: u64 = S + 3_600_000;
    const SETTLE: u64 = 300_000;
    // One scrape a second: live rises by 5 MB/s, req by 12 MB/s and neg by 7 MB/s after the settle time; req jumps by
    // 1 GB inside it.
    let mut history = Vec::new();
    for t in (0..=3600u64).map(|s| S + s * 1000) {
        let secs = (t - S) / 1000;
        let after = secs.saturating_sub(300);
        let req = 1_000_000_000 * u64::from(secs >= 100) + 12_000_000 * after;
        let text = format!(
            "# TYPE bb_net_received_bytes_total counter\nbb_net_received_bytes_total{{method=\"live\"}} {}\n\
             bb_net_received_bytes_total{{method=\"req\"}} {req}\nbb_net_received_bytes_total{{method=\"neg\"}} {}\n",
            5_000_000 * secs,
            7_000_000 * after
        );
        let v = stack::metric_without(
            &text,
            "bb_net_received_bytes_total",
            Some("method=\"live\""),
        )
        .unwrap();
        history.push((t, v));
    }
    // The credit: 5 in the settle time, then 1.0 per tick but 1.2 at tick 5 and 0.9 at tick 6, sampled each second.
    let credit: Vec<(u64, f64)> = (0..3600u64)
        .map(|s| {
            let v = match s {
                0..300 => 5.0,
                350..360 => 1.2,
                360..370 => 0.9,
                _ => 1.0,
            };
            (S + s * 1000, v)
        })
        .collect();
    let memory: Vec<(u64, f64)> = (0..3600u64)
        .map(|s| {
            (
                S + s * 1000,
                if s < 600 {
                    100.0
                } else if s >= 3000 {
                    105.0
                } else {
                    300.0
                },
            )
        })
        .collect();
    let facts = row3::Facts {
        start_ms: S,
        end_ms: END,
        settle_ms: SETTLE,
        credit,
        history_bytes: history,
        collect_memory: memory,
        live_p95_s: Some(2.5),
        parts_max: Some(140.0),
        inserts_before: [3.0, 1.0],
        inserts_after: [3.0, 4.0],
    };
    let got: std::collections::HashMap<&str, f64> = row3::measures(&facts).into_iter().collect();
    let close = |name: &str, want: f64| {
        assert!(
            (got[name] - want).abs() < 1e-9,
            "{name}: {} want {want}",
            got[name]
        );
    };
    assert_eq!(got.len(), 7);
    // From 300 s (the first sample there) to the last sample before 3,600 s: 3,299 s at 19 MB/s.
    close("history_mb_s", 19.0);
    close("credit_spread", 0.2);
    close("collector_memory_last_first", 1.05);
    close("live_p95_s", 2.5);
    close("parts_max", 140.0);
    close("inserts_delayed", 0.0);
    close("inserts_rejected", 3.0);
    // No tick after the settle time: no credit_spread, so the row is not run.
    let short = row3::Facts {
        end_ms: S + SETTLE,
        ..facts
    };
    assert!(
        row3::measures(&short)
            .iter()
            .all(|(n, _)| *n != "credit_spread")
    );
}

// Property: at its start a run removes the `work` folder of a run whose process is gone (the pid in `work/pid`),
// and keeps the folder of a live process and one with no pid; the report folder around a removed `work` stays.
// Source of truth: a child process that exited (its pid is gone) and this process.
#[test]
fn dead_work_removed() {
    use bigbrotr_replay::loadtest::remove_dead_work;
    let runs = Path::new(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    for (run, pid) in [
        ("dead", Some(dead)),
        ("live", Some(std::process::id())),
        ("none", None),
    ] {
        let work = runs.join(run).join("work");
        std::fs::create_dir_all(work.join("store")).unwrap();
        std::fs::write(work.join("store/events.bin"), [0u8; 64]).unwrap();
        if let Some(pid) = pid {
            std::fs::write(work.join("pid"), pid.to_string()).unwrap();
        }
    }
    let removed = remove_dead_work(&runs).unwrap();
    assert_eq!(removed, [runs.join("dead/work")]);
    assert!(!runs.join("dead/work").exists() && runs.join("dead").exists());
    assert!(runs.join("live/work/store/events.bin").exists());
    assert!(runs.join("none/work/store/events.bin").exists());
    assert!(remove_dead_work(&runs.join("absent")).unwrap().is_empty());
    std::fs::remove_dir_all(&runs).unwrap();
}

/// The collect image of tests/load/compose.yaml, built from tests/load/Dockerfile.
mod image {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use super::{TempStack, docker, fresh_name, stack};

    /// A source tree in the layout that tests/load/Dockerfile copies: the crate `bigbrotr-net` with the feature
    /// `test-dial` and the constant `MARK`, and the binary `bigbrotr`, which prints it. Every file has the time
    /// `mtime`: COPY keeps it, and cargo judges a workspace crate fresh by it.
    fn tree(dir: &Path, mark: &str, mtime: SystemTime) {
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/net\", \"crates/bigbrotr\"]\nresolver = \"3\"\n".to_owned(),
            ),
            (
                "Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"bigbrotr\"\nversion = \"0.1.0\"\ndependencies = [\n \
                 \"bigbrotr-net\",\n]\n\n[[package]]\nname = \"bigbrotr-net\"\nversion = \"0.1.0\"\n"
                    .to_owned(),
            ),
            (
                "crates/net/Cargo.toml",
                "[package]\nname = \"bigbrotr-net\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[features]\n\
                 test-dial = []\n"
                    .to_owned(),
            ),
            (
                "crates/net/src/lib.rs",
                format!("pub const MARK: &str = \"{mark}\";\n"),
            ),
            (
                "crates/bigbrotr/Cargo.toml",
                "[package]\nname = \"bigbrotr\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n\
                 bigbrotr-net = { path = \"../net\" }\n"
                    .to_owned(),
            ),
            (
                "crates/bigbrotr/src/main.rs",
                "fn main() {\n    println!(\"{}\", bigbrotr_net::MARK);\n}\n".to_owned(),
            ),
            ("migrations/none", String::new()),
            ("config/none", String::new()),
            ("design/study/system/none", String::new()),
            ("design/brand/png/social-card.png", String::new()),
        ];
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }
    }

    /// The stack of tests/load/compose.yaml copied into the tree `dir`, in a project of the test, with the image of
    /// that project removed at the end (`TempStack`). Its compose file builds the tree, as tests/load/compose.yaml
    /// builds a checkout.
    struct TreeStack(TempStack);

    impl TreeStack {
        fn new(dir: &Path) -> TreeStack {
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/load");
            let load = dir.join("tests/load");
            std::fs::create_dir_all(&load).unwrap();
            for file in ["compose.yaml", "Dockerfile"] {
                std::fs::copy(repo.join(file), load.join(file)).unwrap();
            }
            let name = fresh_name();
            let run = dir.join("run");
            std::fs::create_dir_all(&run).unwrap();
            let stack =
                stack::Stack::prepare(&load.join("compose.yaml"), &run, &[], &[], "24GB", 0.0)
                    .unwrap()
                    .in_project(&name);
            TreeStack(TempStack { stack, dir: run })
        }

        fn build(&self) {
            self.0.stack.run(&["build", "collect"]).unwrap();
        }

        /// The image of the service `collect` as the compose file names it for this project.
        fn image(&self) -> String {
            let doc: serde_json::Value =
                serde_json::from_str(&self.0.stack.run(&["config", "--format", "json"]).unwrap())
                    .unwrap();
            doc["services"]["collect"]["image"]
                .as_str()
                .unwrap()
                .to_owned()
        }

        /// What the binary of that image prints. `docker run`, not `compose run`: the start of a service creates the
        /// network of the project, and a busy host can have no address pool left for it.
        fn output(&self) -> String {
            docker(&["run", "--rm", &self.image()])
        }
    }

    // Property (#1955): a stack of tests/load/compose.yaml starts the binary built from the sources of its own tree,
    // never the crates that a build of another tree left in a cache, nor the image that another tree built. Hostile:
    // tree A is built first, so its outputs are newer than every file of tree B, which differs from A only in the
    // content of one source file of a library crate, under the same paths and with the same Cargo.lock. Race: B and a
    // third such tree C build at the same time, and A starts after both were built (a build of another checkout
    // between the build and the start of a run). The first build runs on a host where no build of these trees ran (the
    // restricted case: nothing to reuse). Source of truth: the mark of each tree, a random text written into its
    // source, against what the built binary prints.
    #[test]
    fn the_image_holds_the_code_of_its_own_tree() {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
        let old = SystemTime::now() - Duration::from_secs(3600);
        let marks: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|t| format!("{}-{t}", fresh_name()))
            .collect();
        let stacks: Vec<TreeStack> = marks
            .iter()
            .enumerate()
            .map(|(i, mark)| {
                let dir = root.join(i.to_string());
                tree(&dir, mark, old);
                TreeStack::new(&dir)
            })
            .collect();
        stacks[0].build();
        std::thread::scope(|s| {
            let c = s.spawn(|| stacks[2].build());
            stacks[1].build();
            c.join().unwrap();
        });
        let printed: Vec<String> = stacks.iter().map(TreeStack::output).collect();
        assert_eq!(printed, marks);
        drop(stacks);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// The ClickHouse data volume of load test row 7: tests/load/row7.yaml over tests/load/compose.yaml
/// (docs/spec/code.md#load-row7).
mod volume {
    use std::path::{Path, PathBuf};

    use bigbrotr_replay::loadtest::ch::Ch;

    use super::{TempStack, fresh_name, stack};

    /// The size of the volume file of the test. The entry point does not depend on it, and a small file starts fast.
    const BYTES: u64 = 512 << 20;

    /// The service `clickhouse` of tests/load/compose.yaml with the overlay of row 7, then the files `overrides`, in
    /// a project and a folder of the test, on a new sparse volume file of `BYTES` in that folder.
    fn volume_stack(overrides: &[&str]) -> TempStack {
        let name = fresh_name();
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
        let volume = dir.join("volume");
        std::fs::create_dir_all(&volume).unwrap();
        std::fs::File::create(volume.join("volume.img"))
            .unwrap()
            .set_len(BYTES)
            .unwrap();
        let load = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/load");
        let mut stack =
            stack::Stack::prepare(&load.join("compose.yaml"), &dir, &[], &[], "24GB", 0.0)
                .unwrap()
                .in_project(&name)
                .and_file(&load.join("row7.yaml"));
        for (i, text) in overrides.iter().enumerate() {
            let file = dir.join(format!("override-{i}.yaml"));
            std::fs::write(&file, text).unwrap();
            stack = stack.and_file(&file);
        }
        stack.set_env("BB_LOAD_VOLUME_DIR", volume.display().to_string());
        TempStack { stack, dir }
    }

    /// The output of the shell command `cmd` in the ClickHouse container of `t`.
    fn sh(t: &TempStack, cmd: &str) -> String {
        t.stack
            .run(&["exec", "-T", "clickhouse", "sh", "-c", cmd])
            .unwrap()
            .trim()
            .to_owned()
    }

    // Property: the overlay of row 7 puts the data folder of ClickHouse on a file system of its own in the volume file,
    // on a loop device of the size of the file, with no blocks kept for root, and ClickHouse takes that file system as
    // its disk `default`: the free disk of the guards is that of the volume. Hostile: the image declares its data
    // folder a volume, so Docker mounts one there first, on the disk of the host; ClickHouse must read the file system
    // over it, never that volume. Restricted: with no `privileged` the start fails, and the log of ClickHouse names
    // the cause. Race: two stacks start at the same time, and each gets a loop device of its own: the device that
    // `losetup -f` names can be taken by the other before the mount, and the entry point then tries the next one.
    // Source of truth: the block device and the file system that the kernel reports in each container (`df`,
    // `blockdev`, `stat -f`), the superblock (`tune2fs -l`), and `system.disks` of ClickHouse.
    #[test]
    fn the_volume_of_row7_is_the_disk_of_clickhouse() {
        let denied = volume_stack(&["services:\n  clickhouse:\n    privileged: false\n"]);
        let err = denied.stack.start(&["clickhouse"]).unwrap_err().to_string();
        let log = denied
            .stack
            .run(&["logs", "--no-color", "clickhouse"])
            .unwrap();
        assert!(
            log.contains("the container needs privileged"),
            "{err}\n{log}"
        );
        drop(denied);

        let (a, b) = (volume_stack(&[]), volume_stack(&[]));
        std::thread::scope(|s| {
            let started = s.spawn(|| b.stack.start(&["clickhouse"]));
            a.stack.start(&["clickhouse"]).unwrap();
            started.join().unwrap().unwrap();
        });
        let device = "df --output=source /var/lib/clickhouse | tail -n 1";
        let (dev_a, dev_b) = (sh(&a, device), sh(&b, device));
        assert!(dev_a.starts_with("/dev/loop"), "{dev_a}");
        assert!(dev_b.starts_with("/dev/loop"), "{dev_b}");
        assert_ne!(dev_a, dev_b);
        assert_eq!(
            sh(&a, &format!("blockdev --getsize64 {dev_a}")),
            BYTES.to_string()
        );
        assert_eq!(
            sh(
                &a,
                &format!("tune2fs -l {dev_a} | grep '^Reserved block count:'")
            ),
            "Reserved block count:     0"
        );
        // The blocks of the file system and their size.
        let fs = sh(&a, "stat -f -c '%b %S' /var/lib/clickhouse");
        let n: Vec<u64> = fs.split(' ').map(|v| v.parse().unwrap()).collect();
        let ch = Ch::parse(&a.stack.ch_url()).unwrap();
        let total: u64 = ch
            .query("SELECT total_space FROM system.disks WHERE name = 'default'")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(total, n[0] * n[1], "{fs}");
    }
}
