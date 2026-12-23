//! `upgrade` (docs/spec/cli.md#upgrade): with no argument the release to take next; with one what was checked, then
//! what was written and the commands that follow. A pipe gets the same lines, with the words of the symbols.

use std::fmt::Write;

use super::form::{DOT, bytes};
use super::inert::inert_line;
use super::screen::wrap;
use super::status::docs;
use crate::cli::Style;
use crate::upgrade::{STEPS, UpgradeDoc};

/// The column where the text of a line starts, and the characters that a terminal of 80 columns leaves it.
const INDENT: usize = 10;
const WIDTH: usize = 80 - INDENT;
/// The column where the word on a command starts.
const SAYS: usize = 30;

/// The release to take next, and the command that takes it.
pub(crate) fn next(doc: &UpgradeDoc, style: &Style) -> String {
    let mut facts = vec![format!("this installation runs {}", doc.from)];
    match (&doc.to, &doc.newest) {
        (Some(to), _) => {
            let day = doc
                .released
                .as_ref()
                .map_or_else(String::new, |day| format!(" ({day})"));
            facts.push(format!("the next release is {to}{day}"));
        }
        (None, _) => facts.push("no release to upgrade to".into()),
    }
    facts.extend(doc.newest.iter().map(|v| format!("newest {v}")));
    let mut s = facts.join(DOT) + "\n";
    if !style.quiet {
        for command in &doc.next {
            let _ = writeln!(s, "to upgrade: {command}");
        }
    }
    s
}

/// What was checked before anything is written.
pub(crate) fn checked(doc: &UpgradeDoc, style: &Style) -> String {
    let mut s = String::new();
    let to = doc.to.as_deref().unwrap_or_default();
    let what = if doc.candidate {
        "candidate build, not a release"
    } else {
        "the next release"
    };
    row(
        &mut s,
        "release",
        &[format!("{} → {to}{DOT}{what} {}", doc.from, style.ok())],
    );
    let mut fetched = vec![format!(
        "compose.yaml, SHA256SUMS{DOT}checksum {}",
        style.ok()
    )];
    fetched.extend(
        doc.source
            .iter()
            .map(|of| format!("from {}", inert_line(of))),
    );
    row(&mut s, "fetch", &fetched);

    let mut images: Vec<String> = doc
        .images
        .iter()
        .map(|i| {
            let now = format!("{} {}", inert_line(&i.name), inert_line(&i.version));
            match &i.was {
                Some(was) if *was != i.version && i.name != "bigbrotr" => {
                    format!("{now} (was {})", inert_line(was))
                }
                _ => now,
            }
        })
        .collect();
    let loose: Vec<String> = doc
        .images
        .iter()
        .filter(|i| !i.pinned)
        .map(|i| inert_line(&i.name))
        .collect();
    images.push(if loose.is_empty() {
        "each pinned by digest".into()
    } else {
        format!("{} no digest: {}", style.attention(), loose.join(", "))
    });
    row(&mut s, "images", &wrap(&images, DOT, WIDTH));
    s
}

/// The backup, the two files and the commands that follow.
pub(crate) fn done(doc: &UpgradeDoc, style: &Style) -> String {
    let mut s = String::new();
    let to = doc.to.as_deref().unwrap_or_default();
    let (kept, wrote) = (
        doc.kept.as_deref().unwrap_or_default(),
        doc.wrote.as_deref().unwrap_or_default(),
    );
    if !style.quiet {
        let backup = match &doc.backup {
            Some(b) => {
                let scheme = b.target.split_once("://").map_or("target", |(s, _)| s);
                let mut facts = vec![format!("{} → {scheme}", b.tag)];
                facts.extend(b.id.clone());
                facts.extend(b.bytes_written.map(|n| format!("{} written", bytes(n))));
                facts.extend(b.elapsed_s.map(|secs| format!("{secs} s {}", style.ok())));
                facts.join(DOT)
            }
            None => format!(
                "none, because no backup target is set {}",
                style.attention()
            ),
        };
        row(&mut s, "backup", &[backup]);
    }
    let files = if doc.dry_run {
        format!("would keep {kept}{DOT}would write {wrote} ({to})")
    } else {
        format!("kept {kept}{DOT}wrote {wrote} ({to})")
    };
    row(&mut s, "compose", &[files]);
    if style.quiet {
        return s;
    }
    if doc.dry_run {
        s.push_str("nothing was changed\n");
        for command in &doc.next {
            let _ = writeln!(s, "to upgrade: {command}");
        }
        return s;
    }
    s.push_str("next:\n");
    for command in &doc.next {
        step(&mut s, command, to);
    }
    let _ = match &doc.backup {
        Some(b) => writeln!(
            s,
            "roll back: {kept} and the backup {}\n  {}",
            b.tag,
            docs(to, "restore#rollback")
        ),
        None => writeln!(s, "roll back: not possible, because there is no backup"),
    };
    s
}

/// The question of an upgrade with no backup target.
pub(crate) fn no_way_back(style: &Style) -> String {
    format!(
        "{} no backup target is set, so this upgrade cannot be rolled back.\n",
        style.attention()
    )
}

/// `label` and the first line beside it; each further line below that one.
fn row(s: &mut String, label: &str, lines: &[String]) {
    for (i, line) in lines.iter().enumerate() {
        let label = if i == 0 { label } else { "" };
        let _ = writeln!(s, "{label:<INDENT$}{line}");
    }
}

/// One command to run next, with what it does when that is not plain.
fn step(s: &mut String, command: &str, to: &str) {
    let [env, migrate, ..] = STEPS;
    let says = if command == env {
        vec![
            format!("(now runs {to}: deploy/, the .env block,"),
            " missing secrets, the key check)".into(),
        ]
    } else if command == migrate {
        vec!["(optional: what the migrations do)".into()]
    } else {
        vec![String::new()]
    };
    for (i, says) in says.iter().enumerate() {
        let command = if i == 0 { command } else { "" };
        let line = format!("  {command:<width$}{says}", width = SAYS - 2);
        let _ = writeln!(s, "{}", line.trim_end());
    }
}
