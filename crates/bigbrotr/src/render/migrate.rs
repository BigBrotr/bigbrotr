//! `migrate` (docs/spec/cli.md#migrate): the migrations applied; with `--dry-run` each pending one with its type and
//! the size of its rewrite, and what the release changes in the configuration file; the check of the backup; the
//! rewrite of each heavy migration in the ledger; then the schema.

use std::fmt::Write;

use bigbrotr_store::migrations::{BackupCheck, BackupResult, FileState, Kind, Planned, Rewrite};

use super::form::{DASH, DOT, count, size, span, word};
use super::inert::{inert, inert_line};
use super::screen::{WIDTH, words};
use crate::cli::Style;
use crate::config::Changes;
use crate::doc::MigrateDoc;

/// With `--dry-run` the schema of each engine now and after, one line per pending migration, the keys that the release
/// changes, the backup, the rewrites, then what runs at start; else one line per migration applied, the backup, the
/// rewrites, then the result. A pipe or a file gets the same lines, with the words of the symbols and bare counts:
/// `migrate --dry-run > plan.txt` is a plan to read, and `tests/acceptance/upgrade.sh` reads its lines from such a
/// file. `-q` leaves out the lines of the migrations applied.
pub(crate) fn migrate(whole: &MigrateDoc, style: &Style) -> String {
    let doc = &whole.store;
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
    if let Some(changes) = &whole.config {
        config(&mut s, changes, style);
    }
    backup(&mut s, &doc.backup, style);
    for r in &doc.rewrites {
        rewrite(&mut s, r);
    }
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
    } else {
        at_start(&mut s, &doc.pending);
    }
    s
}

/// `NNNN` of the full name `NNNN_<name>`.
fn number(p: &Planned) -> &str {
    p.name.split_once('_').map_or(&p.name, |(n, _)| n)
}

/// One line per pending migration: its engine, name, type and the size of its rewrite, and for a heavy one the free
/// disk it needs. Then the files that are no migration, when they wait too.
fn pending(s: &mut String, doc: &bigbrotr_store::MigrateDoc, style: &Style) {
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
        let kind = word(&p.kind);
        let estimate = if p.estimate_s == 0 {
            "< 1 s".to_owned()
        } else {
            format!("about {}", span(p.estimate_s.saturating_mul(1000)))
        };
        let head = format!("  {engine} {:<width$}  ", p.name);
        if p.kind == Kind::Online {
            let _ = writeln!(s, "{head}{kind:<6}  {estimate}");
            continue;
        }
        let _ = writeln!(s, "{head}{kind:<6}  {estimate}");
        let _ = writeln!(
            s,
            "     {} partitions{DOT}{} rows{DOT}{}",
            count(style, p.partitions),
            count(style, p.rows),
            size(p.bytes)
        );
        let free = p.free_bytes.map_or_else(
            || DASH.to_owned(),
            |f| {
                let mark = if f >= p.needs_free_bytes {
                    style.ok()
                } else {
                    style.attention()
                };
                format!("{} {mark}", size(f))
            },
        );
        let _ = writeln!(
            s,
            "     needs {} free at most, one partition at a time\n     free now {free}",
            size(p.needs_free_bytes)
        );
    }
    for (name, _, changes) in waits() {
        let online = word(&Kind::Online);
        let _ = writeln!(s, "  ch {name:<width$}  {online}  {changes}");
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

/// The keys that the release adds and the keys of the file that this binary does not read, then for each of these the
/// error of `config check`; or why the file was not read. The names come from the file, so they print inert.
fn config(s: &mut String, changes: &Changes, style: &Style) {
    if let Some(why) = &changes.not_read {
        s.push_str("config  not read\n");
        under(s, "  ", why, style);
        return;
    }
    let list = |keys: Vec<&str>| match keys.as_slice() {
        [] => "none".to_owned(),
        keys => keys.join(", "),
    };
    let new = list(changes.new_keys.iter().map(String::as_str).collect());
    let removed = list(changes.removed_keys.iter().map(|r| &*r.key).collect());
    let keys = format!("new keys: {new}{DOT}removed keys: {removed}");
    under(s, "config  ", &keys, style);
    for key in &changes.removed_keys {
        under(s, "  ", &key.message, style);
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
    let tag = &b.tag;
    let text = match b.result {
        BackupResult::NotNeeded => return,
        // The id is a folder name at the backup target, which this binary did not write.
        BackupResult::Found => format!(
            "{tag} of {} {}",
            b.id.as_deref().map_or_else(|| DASH.to_owned(), inert_line),
            style.ok()
        ),
        BackupResult::Restored => format!(
            "{tag} not needed: restored from backup {}, nothing written since",
            b.id.as_deref().map_or_else(|| DASH.to_owned(), inert_line)
        ),
        BackupResult::Missing => format!(
            "{} {tag} missing: migrate refuses without it\n  bigbrotr backup run --tag {tag}",
            style.fail()
        ),
        BackupResult::Skipped => format!(
            "{} {tag} skipped: with --no-backup a rollback is impossible",
            style.attention()
        ),
        BackupResult::NoTarget => format!("{tag} not checked: no backup target is set"),
        BackupResult::NoRecordRows => format!("{tag} not needed: the record holds no row"),
    };
    let _ = writeln!(s, "backup  {text}");
}

/// The rewrite of one heavy migration in the ledger, with its state and the command that goes on from it.
fn rewrite(s: &mut String, r: &Rewrite) {
    let next = match r.state.as_str() {
        "waiting" => format!("\n  bigbrotr migrate --confirm={}", r.name),
        "queued" => {
            format!("{DOT}maintain rewrites it in the background\n  progress: bigbrotr status")
        }
        "running" => "\n  progress: bigbrotr status".to_owned(),
        _ => String::new(),
    };
    let _ = writeln!(s, "rewrite {} {}{next}", r.name, r.state);
}

/// What a run without `--dry-run` does: the online migrations, and the schema part of each heavy one, at once; the
/// rewrite of each heavy one waits for its `--confirm`.
fn at_start(s: &mut String, pending: &[Planned]) {
    s.push_str("at start: online migrations\n");
    for p in pending.iter().filter(|p| p.kind == Kind::Heavy) {
        let _ = writeln!(
            s,
            "the rewrite of {} waits while collection runs on the new schema:\n  bigbrotr migrate --confirm={}",
            number(p),
            p.name
        );
    }
}
