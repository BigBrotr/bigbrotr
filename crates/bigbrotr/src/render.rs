//! The text of each document for people (docs/spec/cli.md#rules): a rendering of its JSON document and nothing more.
//! Each printer takes the document and the style, no store and no clock, so the same document gives the same text;
//! every string from a relay or an author passes `inert` (docs/spec/security.md#output).

use std::fmt::Write;

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_store::ops::backup::Report;
use bigbrotr_store::ops::doctor::{DoctorDoc, Severity};
use bigbrotr_store::ops::prune::PruneDoc;
use bigbrotr_store::ops::scrub::ScrubDoc;
use bigbrotr_store::ops::{Marks, OpsReport};

use self::form::Listing;
use self::screen::Screen;
use crate::cli::Style;

pub(crate) mod backup;
pub(crate) mod census;
mod config;
pub(crate) mod event;
pub(crate) mod form;
pub(crate) mod inert;
pub(crate) mod mark;
pub(crate) mod migrate;
pub(crate) mod plan;
pub(crate) mod query;
pub(crate) mod reference;
pub(crate) mod relay;
pub(crate) mod screen;
pub(crate) mod sql;
pub(crate) mod status;
pub(crate) mod upgrade;

#[cfg(test)]
mod examples;
#[cfg(test)]
mod golden_texts;
#[cfg(test)]
mod modes;

pub(crate) use config::config_check;
use form::{size, thousands};
pub(crate) use inert::{ascii, inert};

/// The document of an operations command.
pub(crate) fn ops(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Doctor(doc) => doctor(doc, style),
        OpsReport::Scrub(doc) => scrub(doc, style),
        OpsReport::Prune(doc) => prune(doc, style),
        OpsReport::Reconcile(doc) => doc.text(),
        OpsReport::Backup(Report::Run(doc)) => doc.render(Marks::PIPE),
        OpsReport::Backup(Report::Verify(doc)) => doc.render(Marks::PIPE),
        OpsReport::Backup(Report::List(doc)) => backup::list(doc, style, &mut Listing::default()),
        OpsReport::RestorePlan(doc) => plan::restore(doc, style),
        OpsReport::Restore(doc) => doc.render(Marks::PIPE),
    }
}

/// `prune` (docs/spec/cli.md#prune): the text of the store, with `✓` and `✗` on a terminal and words in a pipe.
pub(crate) fn prune(doc: &PruneDoc, style: &Style) -> String {
    marked(style, |marks| doc.render(marks))
}

/// The plan of a prune, before its question.
pub(crate) fn prune_plan(plan: &OpsReport, style: &Style) -> String {
    match plan {
        OpsReport::Prune(doc) => marked(style, |marks| doc.plan(marks)),
        _ => ops(plan, style),
    }
}

/// The end of a prune whose plan was read at the question.
pub(crate) fn prune_result(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Prune(doc) => marked(style, |marks| doc.result(marks)),
        _ => ops(report, style),
    }
}

fn marked(style: &Style, text: impl FnOnce(Marks) -> String) -> String {
    let (ok, error) = (style.ok(), style.fail());
    text(Marks {
        ok: &ok,
        error: &error,
    })
}

/// `doctor`: one line per section, then the count, then each problem with its fixes (docs/spec/cli.md#doctor). `-q`:
/// the count and the problems. In a pipe each section line is one row per item: section, item, value, mark.
pub(crate) fn doctor(doc: &DoctorDoc, style: &Style) -> String {
    let mut s = String::new();
    let mark = |good: bool| if good { style.ok() } else { style.fail() };
    if !style.quiet {
        let e = &doc.engines;
        let (ch, pg) = (doc.schema.clickhouse, doc.schema.postgres);
        let mut sections: Vec<(&str, Vec<Item>)> = vec![
            (
                "engines",
                vec![
                    Item::check("clickhouse", &e.clickhouse.version, e.clickhouse.reachable),
                    Item::check("postgres", &e.postgres.version, e.postgres.reachable),
                ],
            ),
            (
                "schema",
                vec![
                    Item::schema("clickhouse", ch.applied, ch.applied == ch.expected),
                    Item::schema("postgres", pg.applied, pg.applied == pg.expected),
                    Item::check("hashes_match", "", ch.hashes_match && pg.hashes_match),
                ],
            ),
        ];
        if let Some(d) = &doc.data {
            let rows = |key, n| {
                if d.exact {
                    Item::count(key, n, None)
                } else {
                    Item::about(key, n)
                }
            };
            sections.push((
                "data",
                [rows("events", d.events), rows("sightings", d.sightings)]
                    .into_iter()
                    .chain(
                        d.relays_with_sightings
                            .map(|n| Item::count("relays_with_sightings", n, None)),
                    )
                    .collect(),
            ));
        }
        if let Some(inv) = &doc.invariants {
            let kept = doc.events_kept_by_prune;
            sections.push((
                "invariants",
                inv.list()
                    .into_iter()
                    .map(|(key, n)| {
                        if doc.prune.is_some() && WRITE_CHAIN.contains(&key) {
                            Item::noted(key, n, "prune in progress")
                        } else {
                            Item::count(key, n, Some(n == 0))
                        }
                    })
                    .chain(kept.map(|n| {
                        Item::noted("events_kept_by_prune", n, "with no sighting, not counted")
                    }))
                    .collect(),
            ));
        }
        if let Some(part) = &doc.invariants_part {
            sections.push((
                "open_day",
                vec![
                    Item::count("epochs", part.epochs, None),
                    Item::count("epochs_checked", part.epochs_checked, None),
                    Item::noted(
                        "events_checked",
                        part.events_checked,
                        "a sample; bigbrotr doctor --full checks all",
                    ),
                ],
            ));
        }
        for (section, items) in &sections {
            if style.tty {
                // The invariants go two to a line, as in the spec: six on one line do not fit 120 columns.
                let per_line = if *section == "invariants" {
                    2
                } else {
                    items.len()
                };
                for (i, chunk) in items.chunks(per_line).enumerate() {
                    let head = if i == 0 {
                        section.replace('_', " ")
                    } else {
                        String::new()
                    };
                    let words: Vec<String> = chunk.iter().map(|item| item.text(&mark)).collect();
                    let _ = writeln!(s, "{head:<11} {}", words.join(" · "));
                }
            } else {
                for item in items {
                    let _ = writeln!(s, "{section}\t{}", item.row(&mark));
                }
            }
        }
        if style.tty {
            let _ = writeln!(
                s,
                "disk        {} free · {:.1} % of the volume",
                size(doc.disk.free_bytes),
                doc.disk.free_ratio * 100.0
            );
        } else {
            let _ = writeln!(s, "disk\tfree_bytes\t{}", doc.disk.free_bytes);
            let _ = writeln!(s, "disk\tfree_ratio\t{}", doc.disk.free_ratio);
        }
        // A gap is a choice of the user: no warning, and in no count.
        let gaps = doc.setup.as_deref().unwrap_or_default();
        let facts = status::setup_facts(gaps, env!("CARGO_PKG_VERSION"));
        if !facts.is_empty() {
            let mut line = Screen::new(style, 12);
            line.row("setup", &[facts]);
            s.push_str(&line.end());
        }
    }
    let summary = &doc.summary;
    if style.tty {
        let _ = writeln!(
            s,
            "{} {} ok · {} · {}",
            mark(doc.ok),
            summary.ok,
            plural(count(summary.warn), "warning"),
            plural(count(summary.fail), "problem")
        );
    } else {
        let _ = writeln!(
            s,
            "{}\t{}\t{}\t{}",
            mark(doc.ok),
            summary.ok,
            summary.warn,
            summary.fail
        );
    }
    for f in &doc.findings {
        match (f.severity, style.tty) {
            // A warning goes on: its detail says what it is ("prune in progress: …"), and its fix is no repair.
            (Severity::Warning, true) => {
                let _ = writeln!(s, "{} {}", style.warning(), f.detail);
                for fix in &f.fix {
                    let _ = writeln!(s, "  {fix}");
                }
            }
            (Severity::Problem, true) => {
                // The spec names an invariant by itself: "cursors beyond acknowledged", not "invariants cursors ...".
                let name = f.key.replace(['.', '_'], " ");
                let name = name.strip_prefix("invariants ").unwrap_or(&name);
                let _ = writeln!(s, "{name}: {}", f.detail);
                let _ = writeln!(s, "Fix it without deleting anything:");
                for fix in &f.fix {
                    let _ = writeln!(s, "  {fix}");
                }
            }
            (severity, false) => {
                let mark = match severity {
                    Severity::Problem => style.fail(),
                    Severity::Warning => style.warning(),
                };
                let _ = writeln!(s, "{mark}\t{}\t{}", f.key, f.detail);
                for fix in &f.fix {
                    let _ = writeln!(s, "fix\t{}\t{fix}", f.key);
                }
            }
        }
    }
    s
}

/// The two invariants of the write chain: a prune between its steps raises them, so while one is `running` they are
/// shown with their note and no mark (docs/spec/data.md#prune-restart).
const WRITE_CHAIN: [&str; 2] = ["sightings_without_event", "events_without_sighting"];

/// One item of a `doctor` section: its key, its value for people and for a pipe, and its check when it has one.
struct Item {
    key: &'static str,
    text: String,
    bare: String,
    good: Option<bool>,
}

impl Item {
    fn check(key: &'static str, value: &str, good: bool) -> Item {
        Item {
            key,
            text: value.to_owned(),
            bare: if value.is_empty() {
                good.to_string()
            } else {
                value.to_owned()
            },
            good: Some(good),
        }
    }

    /// A schema version: `0014` for people, `14` in a pipe.
    fn schema(key: &'static str, applied: u32, good: bool) -> Item {
        Item {
            key,
            text: format!("{applied:04}"),
            bare: applied.to_string(),
            good: Some(good),
        }
    }

    fn count(key: &'static str, n: u64, good: Option<bool>) -> Item {
        Item {
            key,
            text: thousands(n),
            bare: n.to_string(),
            good,
        }
    }

    /// A count that is not judged now, with the reason: `events without sighting 5 (prune in progress)`.
    fn noted(key: &'static str, n: u64, note: &str) -> Item {
        Item {
            key,
            text: format!("{} ({note})", thousands(n)),
            bare: format!("{n}\t{note}"),
            good: None,
        }
    }

    /// The rows of the parts in place of an exact count: `events about 1,712,408,113`.
    fn about(key: &'static str, n: u64) -> Item {
        Item {
            key,
            text: format!("about {}", thousands(n)),
            bare: format!("{n}\tthe rows of the parts, not an exact count"),
            good: None,
        }
    }

    /// `clickhouse 0014 ✓`, `hashes match ✓`.
    fn text(&self, mark: &impl Fn(bool) -> String) -> String {
        let mut words = vec![self.key.replace('_', " ")];
        if !self.text.is_empty() {
            words.push(self.text.clone());
        }
        if let Some(good) = self.good {
            words.push(mark(good));
        }
        words.join(" ")
    }

    /// `clickhouse\t14\tok`, `events\t1712408113`.
    fn row(&self, mark: &impl Fn(bool) -> String) -> String {
        match self.good {
            Some(good) => format!("{}\t{}\t{}", self.key, self.bare, mark(good)),
            None => format!("{}\t{}", self.key, self.bare),
        }
    }
}

/// `scrub`: the result line, then the first 100 bad ids, one per line (docs/spec/cli.md#short-commands). The text is
/// the result, so `-q` prints the same.
pub(crate) fn scrub(doc: &ScrubDoc, style: &Style) -> String {
    let mark = if doc.ok { style.ok() } else { style.fail() };
    let mut s = if style.tty {
        format!(
            "{mark} checked {} · bad id {} · bad signature {}\n",
            thousands(doc.checked),
            thousands(doc.bad_id),
            thousands(doc.bad_sig)
        )
    } else {
        format!("{mark}\t{}\t{}\t{}\n", doc.checked, doc.bad_id, doc.bad_sig)
    };
    for id in &doc.bad_ids {
        let _ = writeln!(s, "{id}");
    }
    s
}

/// A failed command, for stderr: what, why, the ways forward with what each shows (docs/spec/cli.md#errors). The detail
/// and the fixes can quote bytes of the record (a ClickHouse error copies the values it failed on,
/// docs/spec/cli.md#sql): each line is inert.
pub(crate) fn problem(p: &ProblemDoc, style: &Style) -> String {
    let what = match (&p.engine, &p.address) {
        (Some(engine), Some(address)) => {
            let engine = match engine.as_str() {
                "clickhouse" => "ClickHouse",
                _ => "PostgreSQL",
            };
            format!("cannot reach {engine} at {}", inert(address))
        }
        _ => p.title.clone(),
    };
    let mut s = format!("{} {what}\n", style.error());
    for line in p.detail.split('\n').filter(|line| !line.is_empty()) {
        let _ = writeln!(s, "{}", inert(line));
    }
    if !p.fix.is_empty() {
        s.push_str("ways forward:\n");
    }
    for fix in &p.fix {
        let way = format!("    {}", inert(fix));
        let _ = match shows(fix) {
            None => writeln!(s, "{way}"),
            Some(what) if screen::width(&way) < SHOWS => writeln!(s, "{way:SHOWS$}{what}"),
            Some(what) => writeln!(s, "{way}\n{:SHOWS$}{what}", ""),
        };
    }
    s
}

/// The column of what a way forward shows.
const SHOWS: usize = 22;

/// What a command of a way forward shows; `None` for a sentence and for a command that says it.
fn shows(command: &str) -> Option<&'static str> {
    match command {
        "bigbrotr doctor" => Some("engines and users"),
        "bigbrotr status collect" => Some("the memory of ClickHouse against its limit"),
        "bigbrotr status disk" => Some("the free space, and what to do"),
        _ if command.starts_with("docker compose ps ") => Some("running? restarting?"),
        _ if command.starts_with("docker compose logs ") => Some("the last error"),
        _ => None,
    }
}

/// A count of the document as the `usize` of `plural`.
fn count(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::ops::OpsReport;
    use bigbrotr_store::ops::doctor::{
        Data, DiskFree, DoctorDoc, DoctorFormat, EngineState, Engines, Finding, Invariants,
        PruneInProgress, SchemaState, Schemas, Severity, Summary,
    };
    use bigbrotr_store::ops::prune::{PruneDoc, PruneFormat};
    use bigbrotr_store::ops::scrub::{ScrubDoc, ScrubFormat};

    use super::{doctor, ops, scrub};
    use crate::cli::Style;

    const TERMINAL: Style = Style {
        tty: true,
        color: false,
        quiet: false,
        width: 80,
    };
    const PIPE: Style = Style {
        tty: false,
        color: false,
        quiet: false,
        width: 80,
    };

    fn quiet(style: Style) -> Style {
        Style {
            quiet: true,
            ..style
        }
    }

    /// The `doctor/1` of the example of docs/spec/cli.md#doctor, cut to the sections of v0.1; `cursors`: the value of
    /// `cursors_beyond_acknowledged`, 41 in the example of a problem.
    fn doctor_doc(cursors: u64) -> DoctorDoc {
        let schema = |n| SchemaState {
            applied: n,
            expected: n,
            hashes_match: true,
        };
        let engine = |v: &str| EngineState {
            reachable: true,
            version: v.to_owned(),
        };
        let findings: Vec<Finding> = (cursors > 0)
            .then(|| Finding {
                key: "invariants.cursors_beyond_acknowledged".into(),
                severity: Severity::Problem,
                detail: "41 cursors claim history the record does not hold".into(),
                fix: vec!["bigbrotr reconcile".into(), "bigbrotr doctor".into()],
            })
            .into_iter()
            .collect();
        let fail = u32::try_from(findings.len()).unwrap_or(0);
        DoctorDoc {
            format: DoctorFormat::V1,
            ok: findings.is_empty(),
            stop: None,
            engines: Engines {
                clickhouse: engine("26.8.59.11"),
                postgres: engine("18.1"),
            },
            schema: Schemas {
                clickhouse: schema(14),
                postgres: schema(9),
            },
            data: Some(Data {
                exact: true,
                events: 1_712_408_113,
                sightings: 16_203_557_004,
                relays_with_sightings: Some(1688),
                first_seen_min: Some("2027-05-12T09:11:41Z".into()),
                first_seen_max: Some("2027-05-18T07:40:09Z".into()),
                span_s: Some(512_308),
            }),
            invariants: Some(Invariants {
                cursors_beyond_acknowledged: cursors,
                ..Invariants::default()
            }),
            events_kept_by_prune: None,
            invariants_checked_to: None,
            invariants_part: None,
            detached_parts: None,
            parts: None,
            disk: DiskFree {
                free_bytes: 3_190_000_000_000,
                free_ratio: 0.886,
                refuse_bytes: Some(31_000_000_000),
                collection_guard_bytes: Some(41_300_000_000),
                history_guard_bytes: Some(51_700_000_000),
            },
            backup: None,
            setup: None,
            wrong_folders: None,
            prune: None,
            findings,
            summary: Summary {
                ok: 10 - fail,
                warn: 0,
                fail,
            },
        }
    }

    // Property: on a terminal each section is one aligned line of symbols, the invariants two to a line, then the
    // count. Source of truth: the lines of the example of docs/spec/cli.md#doctor that v0.1 reports (no users, no
    // "in ./data", no stored invariants, no disk thresholds).
    #[test]
    fn doctor_terminal_is_the_spec_example() {
        assert_eq!(
            doctor(&doctor_doc(0), &TERMINAL),
            "\
engines     clickhouse 26.8.59.11 ✓ · postgres 18.1 ✓
schema      clickhouse 0014 ✓ · postgres 0009 ✓ · hashes match ✓
data        events 1,712,408,113 · sightings 16,203,557,004 · relays with sightings 1,688
invariants  sightings without event 0 ✓ · events without sighting 0 ✓
            sessions beyond data 0 ✓ · cursors beyond acknowledged 0 ✓
            relays missing in clickhouse 0 ✓ · identity sequences behind data 0 ✓
disk        3.19 TB free · 88.6 % of the volume
✓ 10 ok · 0 warnings · 0 problems
"
        );
    }

    // Property: a problem marks its line `✗`, the count says `1 problem`, and the problem follows with its fixes;
    // `-q` keeps only the count and the problems. Source of truth: the example of a problem of
    // docs/spec/cli.md#doctor and the `-q` row of docs/spec/cli.md#output ("the last line and the problems").
    #[test]
    fn doctor_terminal_problem_and_quiet() {
        let doc = doctor_doc(41);
        let text = doctor(&doc, &TERMINAL);
        assert!(
            text.contains(
                "\n            sessions beyond data 0 ✓ · cursors beyond acknowledged 41 ✗\n"
            ),
            "{text}"
        );
        let tail = "\
✗ 9 ok · 0 warnings · 1 problem
cursors beyond acknowledged: 41 cursors claim history the record does not hold
Fix it without deleting anything:
  bigbrotr reconcile
  bigbrotr doctor
";
        assert!(text.ends_with(tail), "{text}");
        assert_eq!(doctor(&doc, &quiet(TERMINAL)), tail);
    }

    // Property: in a pipe there is no symbol, no header and no separator in a number: one tab-separated row per item,
    // the marks as words. Source of truth: the "Pipe or file" row of docs/spec/cli.md#output and the values of the
    // document.
    #[test]
    fn doctor_pipe_rows_and_quiet() {
        let doc = doctor_doc(41);
        let text = doctor(&doc, &PIPE);
        assert_eq!(
            text,
            "\
engines\tclickhouse\t26.8.59.11\tok
engines\tpostgres\t18.1\tok
schema\tclickhouse\t14\tok
schema\tpostgres\t9\tok
schema\thashes_match\ttrue\tok
data\tevents\t1712408113
data\tsightings\t16203557004
data\trelays_with_sightings\t1688
invariants\tsightings_without_event\t0\tok
invariants\tevents_without_sighting\t0\tok
invariants\tsessions_beyond_data\t0\tok
invariants\tcursors_beyond_acknowledged\t41\terror:
invariants\trelays_missing_in_clickhouse\t0\tok
invariants\tidentity_sequences_behind_data\t0\tok
disk\tfree_bytes\t3190000000000
disk\tfree_ratio\t0.886
error:\t9\t0\t1
error:\tinvariants.cursors_beyond_acknowledged\t41 cursors claim history the record does not hold
fix\tinvariants.cursors_beyond_acknowledged\tbigbrotr reconcile
fix\tinvariants.cursors_beyond_acknowledged\tbigbrotr doctor
"
        );
        let quiet = doctor(&doc, &quiet(PIPE));
        assert!(text.ends_with(&quiet), "{quiet}");
        assert!(quiet.starts_with("error:\t9\t0\t1\n"), "{quiet}");
        assert!(!text.contains('✓') && !text.contains('✗') && !text.contains(','));
    }

    // Property: the color goes on the symbol only, never on the sentence. Source of truth: docs/spec/cli.md#output.
    #[test]
    fn doctor_color_on_the_symbol_only() {
        let colored = Style {
            color: true,
            ..TERMINAL
        };
        let text = doctor(&doctor_doc(0), &colored);
        assert!(
            text.ends_with("\x1b[32m✓\x1b[0m 10 ok · 0 warnings · 0 problems\n"),
            "{text}"
        );
    }

    /// The `doctor/1` of a database with a prune stopped after step 2: the events of its months have no sighting.
    fn stopped_prune() -> DoctorDoc {
        let mut doc = doctor_doc(0);
        doc.invariants = Some(Invariants {
            events_without_sighting: 6,
            ..Invariants::default()
        });
        doc.prune = Some(PruneInProgress {
            id: 1,
            what: "months".into(),
            months: vec![202_411, 202_412],
            step: 2,
        });
        doc.findings = vec![Finding {
            key: "prune".into(),
            severity: Severity::Warning,
            detail: "prune in progress: months 2024-11 → 2024-12, step 2 of 3".into(),
            fix: vec!["the next start of maintain finishes it".into()],
        }];
        doc.summary = Summary {
            ok: 10,
            warn: 1,
            fail: 0,
        };
        doc
    }

    // Property: while a prune runs, the two invariants of the write chain carry the note "prune in progress" and no
    // mark, the other four keep theirs, and the warning is printed as a warning with its fix, never under "Fix it
    // without deleting anything"; in a pipe the note is the fourth cell and the warning row starts with `warning:`.
    // Source of truth: docs/spec/cli.md#doctor ("warns `prune in progress: <what> <arg>, step <n> of 3` and does not
    // count events_without_sighting and sightings_without_event") and docs/spec/data.md#prune-restart.
    #[test]
    fn doctor_prune_in_progress() {
        let doc = stopped_prune();
        let text = doctor(&doc, &TERMINAL);
        assert!(
            text.contains(
                "invariants  sightings without event 0 (prune in progress) · events without sighting 6 (prune in \
                 progress)\n            sessions beyond data 0 ✓ · cursors beyond acknowledged 0 ✓\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "✓ 10 ok · 1 warning · 0 problems\nwarning: prune in progress: months 2024-11 → 2024-12, step 2 of \
                 3\n  the next start of maintain finishes it\n"
            ),
            "{text}"
        );
        assert!(!text.contains("Fix it without deleting anything"), "{text}");
        let pipe = doctor(&doc, &PIPE);
        assert!(
            pipe.contains("invariants\tevents_without_sighting\t6\tprune in progress\n"),
            "{pipe}"
        );
        assert!(
            pipe.ends_with(
                "warning:\tprune\tprune in progress: months 2024-11 → 2024-12, step 2 of 3\nfix\tprune\tthe next \
                 start of maintain finishes it\n"
            ),
            "{pipe}"
        );
        // With no prune running the same values are judged.
        let judged = doctor(
            &DoctorDoc {
                prune: None,
                ..stopped_prune()
            },
            &TERMINAL,
        );
        assert!(judged.contains("events without sighting 6 ✗"), "{judged}");
    }

    // Property: the events that a prune kept with no sighting have a line of their own in the section, with their number
    // and no mark; with none there is no line (`doctor_terminal_is_the_spec_example`). Source of truth:
    // docs/spec/cli.md#doctor ("events kept by prune").
    #[test]
    fn doctor_names_the_events_kept() {
        let doc = DoctorDoc {
            events_kept_by_prune: Some(1_204),
            ..doctor_doc(0)
        };
        let text = doctor(&doc, &TERMINAL);
        let line =
            "\n            events kept by prune 1,204 (with no sighting, not counted)\ndisk ";
        assert!(text.contains(line), "{text}");
        let pipe = doctor(&doc, &PIPE);
        let row = "invariants\tevents_kept_by_prune\t1204\twith no sighting, not counted\n";
        assert!(pipe.contains(row), "{pipe}");
    }

    // Property: the result line of a prune has `✓` on a terminal and `ok` in a pipe. Source of truth: the example of
    // docs/spec/cli.md#prune ("✓ dropped 49 months · … · marker removed for 2020-11 → 2024-12") and the "Pipe or file"
    // row of docs/spec/cli.md#output.
    #[test]
    fn prune_marks_of_the_terminal() {
        let doc = PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            what: "months".into(),
            before: Some("2025-01".into()),
            since: Some("2025-01-01".into()),
            kinds: Vec::new(),
            to: None,
            import: None,
            author: None,
            event: None,
            dry_run: false,
            months: vec![202_011, 202_412],
            samples_months: Vec::new(),
            events: None,
            rows: 1_000,
            bytes: 412_000_000_000,
            id: Some(1),
            finished: Vec::new(),
            rebuilds: Vec::new(),
            free_bytes: Some(412_000_000_000),
        };
        let doc = OpsReport::Prune(Box::new(doc));
        let terminal = ops(&doc, &TERMINAL);
        let check = "check    bigbrotr.toml: since = \"2025-01-01\" ✓\n";
        assert!(terminal.contains(check), "{terminal}");
        let last = terminal.lines().last().unwrap();
        assert!(last.starts_with("✓ dropped 2 months"), "{terminal}");
        assert!(
            last.ends_with(
                "marker removed for 2020-11 → 2024-12 (presence there: unknown, removed)"
            ),
            "{terminal}"
        );
        let pipe = ops(&doc, &PIPE);
        assert!(
            pipe.lines().last().unwrap().starts_with("ok dropped"),
            "{pipe}"
        );
        assert!(!pipe.contains('✓'), "{pipe}");
    }

    fn scrub_doc(bad_ids: &[&str]) -> ScrubDoc {
        let bad = u64::try_from(bad_ids.len()).unwrap_or(u64::MAX);
        ScrubDoc {
            format: ScrubFormat::V1,
            ok: bad == 0,
            stop: None,
            checked: 167_425_709,
            bad,
            bad_id: bad,
            bad_sig: 0,
            bad_ids: bad_ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    // Property: one result line `checked N · bad id N · bad signature N`, then the bad ids, one per line; in a pipe the
    // same line as words and bare numbers; `-q` prints the same result. Source of truth: the `scrub` row of
    // docs/spec/cli.md#short-commands and the rows of docs/spec/cli.md#output.
    #[test]
    fn scrub_terminal_pipe_and_quiet() {
        let good = scrub_doc(&[]);
        assert_eq!(
            scrub(&good, &TERMINAL),
            "✓ checked 167,425,709 · bad id 0 · bad signature 0\n"
        );
        assert_eq!(scrub(&good, &PIPE), "ok\t167425709\t0\t0\n");
        let id = "5d1e40aa".repeat(8);
        let bad = scrub_doc(&[&id]);
        let terminal = format!("✗ checked 167,425,709 · bad id 1 · bad signature 0\n{id}\n");
        assert_eq!(scrub(&bad, &TERMINAL), terminal);
        assert_eq!(scrub(&bad, &quiet(TERMINAL)), terminal);
        assert_eq!(
            scrub(&bad, &PIPE),
            format!("error:\t167425709\t1\t0\n{id}\n")
        );
        assert_eq!(scrub(&bad, &quiet(PIPE)), scrub(&bad, &PIPE));
    }
}
