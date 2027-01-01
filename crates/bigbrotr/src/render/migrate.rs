//! `migrate` (docs/spec/cli.md#migrate): the migrations applied; with `--dry-run` each pending one; the check of the backup;
//! then the schema.

use std::fmt::Write;

use bigbrotr_store::migrations::{BackupCheck, BackupResult, FileState, Planned};

use super::form::{DASH, DOT, minute};
use super::inert::inert;
use super::screen::{WIDTH, words};
use crate::cli::Style;
use bigbrotr_store::MigrateDoc;

/// With `--dry-run` the schema of each engine now and after, one line per pending migration, the backup, then what runs at
/// start; else one line per migration applied, the backup, then the result. A pipe or a file gets the same lines, with the
/// words of the symbols:
/// `migrate --dry-run > plan.txt` is a plan to read, and `tests/acceptance/upgrade.sh` reads its lines from such a
/// file. `-q` leaves out the lines of the migrations applied.
pub(crate) fn migrate(doc: &MigrateDoc, style: &Style) -> String {
    let mut s = String::new();
    if !style.quiet {
        for a in &doc.applied {
            let _ = writeln!(
                s,
                "{} {} {:04}_{} applied",
                style.ok(),
                a.engine,
                a.version,
                a.name
            );
        }
        if doc.statistics == FileState::Applied {
            let _ = writeln!(s, "{} clickhouse statistics applied", style.ok());
            counted_again(&mut s, &doc.counted_again, style);
        }
        if doc.views == FileState::Applied {
            let _ = writeln!(s, "{} clickhouse views applied", style.ok());
        }
    }
    let (ch, pg) = (doc.schema.clickhouse, doc.schema.postgres);
    if !doc.pending.is_empty() {
        let after = |engine: &str, now: u32| match doc.pending.iter().rfind(|p| p.engine == engine)
        {
            Some(p) => format!("{now:04} → {}", number(p)),
            None => format!("{now:04}"),
        };
        let _ = writeln!(
            s,
            "schema  clickhouse {}{DOT}postgres {}",
            after("clickhouse", ch),
            after("postgres", pg)
        );
    }
    pending(&mut s, doc, style);
    backup(&mut s, &doc.backup, style);
    let files = [Some(doc.statistics), Some(doc.views), doc.access];
    if doc.pending.is_empty() && !files.contains(&Some(FileState::Pending)) {
        let result = if doc.applied.is_empty() && !files.contains(&Some(FileState::Applied)) {
            "nothing to apply"
        } else {
            "applied"
        };
        let _ = writeln!(
            s,
            "{} {result}{DOT}schema clickhouse {ch:04}{DOT}postgres {pg:04}",
            style.ok()
        );
    }
    s
}

/// `NNNN` of the full name `NNNN_<name>`.
fn number(p: &Planned) -> &str {
    p.name.split_once('_').map_or(&p.name, |(n, _)| n)
}

/// One line per pending migration: its engine and its name. Then the files that are no migration, when they wait too.
fn pending(s: &mut String, doc: &MigrateDoc, style: &Style) {
    let again = match doc.counted_again.len() {
        0 => "no number changes".to_owned(),
        1 => "1 table is counted again".to_owned(),
        n => format!("{n} tables are counted again"),
    };
    let files = [
        ("statistics", Some(doc.statistics), again),
        ("views", Some(doc.views), "no row changes".to_owned()),
        ("access", doc.access, "ClickHouse starts again".to_owned()),
    ];
    let waits = || {
        files
            .iter()
            .filter(|(_, state, _)| *state == Some(FileState::Pending))
    };
    let names = doc.pending.iter().map(|p| p.name.chars().count());
    let width = names
        .chain(waits().map(|(name, ..)| name.len()))
        .max()
        .unwrap_or(0);
    for p in &doc.pending {
        let engine = match p.engine.as_str() {
            "clickhouse" => "ch",
            "postgres" => "pg",
            other => other,
        };
        let _ = writeln!(s, "  {engine} {}", p.name);
    }
    for (name, _, changes) in waits() {
        let _ = writeln!(s, "  ch {name:<width$}  {changes}");
        if *name == "statistics" {
            counted_again(s, &doc.counted_again, style);
        }
    }
}

/// The tables whose numbers maintain counts again, under the line of their file.
fn counted_again(s: &mut String, tables: &[String], style: &Style) {
    if !tables.is_empty() {
        under(s, "     counted again: ", &tables.join(", "), style);
    }
}

/// `text` after `head`; on a terminal its next lines stand under its first word.
fn under(s: &mut String, head: &str, text: &str, style: &Style) {
    let text = inert(text);
    let indent = head.len();
    let lines = if style.tty {
        words(&text, WIDTH - indent)
    } else {
        vec![text]
    };
    for (i, line) in lines.iter().enumerate() {
        let head = if i == 0 { head } else { "" };
        let _ = writeln!(s, "{head:<indent$}{line}");
    }
}

/// The check of the backup before the migrations; none when nothing was pending.
fn backup(s: &mut String, b: &BackupCheck, style: &Style) {
    let text = match b.result {
        BackupResult::NotNeeded => return,
        BackupResult::Found => {
            let at = b.saved_ms.map_or_else(|| DASH.to_owned(), minute);
            format!("that of {at} UTC {}", style.ok())
        }
        BackupResult::Missing => format!(
            "{} none of the last day: migrate refuses without it\n  bigbrotr backup now",
            style.fail()
        ),
        BackupResult::Skipped => format!(
            "{} none was asked for: with --no-backup there is no way back",
            style.attention()
        ),
        BackupResult::NoTarget => "not checked: no backup target is set".to_owned(),
        BackupResult::NoRecordRows => "not needed: the record holds no row".to_owned(),
    };
    let _ = writeln!(s, "backup  {text}");
}
