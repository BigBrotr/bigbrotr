//! `upgrade` (docs/spec/cli.md#upgrade): with no argument the release to take next; with one what was checked, then
//! what was written and the commands that follow.

use super::form::bytes;
use super::inert::inert;
use super::mark::Mark;
use super::screen::Screen;
use super::status::docs;
use crate::cli::Style;
use crate::upgrade::{STEPS, UpgradeDoc};

/// The column where the text of a line starts.
const LABEL: usize = 10;
/// The column where the word on a command starts.
const SAYS: usize = 30;

/// The release to take next, and the command that takes it.
pub(crate) fn next(doc: &UpgradeDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let mut facts = vec![match &doc.to {
        Some(to) => {
            let day = doc.released.as_ref();
            let day = day.map_or_else(String::new, |day| format!(" ({day})"));
            format!("the next release is {to}{day}")
        }
        None => "no release to upgrade to".into(),
    }];
    facts.extend(doc.newest.iter().map(|v| format!("newest {v}")));
    s.name(&format!("this installation runs {}", doc.from), &facts);
    to_upgrade(&mut s, doc);
    s.end()
}

/// What was checked before anything is written.
pub(crate) fn checked(doc: &UpgradeDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let to = doc.to.as_deref().unwrap_or_default();
    let what = if doc.candidate {
        "candidate build, not a release"
    } else {
        "the next release"
    };
    let (arrow, ok) = (Mark::To.show(style), style.ok());
    s.row(
        "release",
        &[vec![
            format!("{} {arrow} {}", doc.from, inert(to)),
            format!("{what} {ok}"),
        ]],
    );
    let source = doc.source.iter().map(|of| format!("from {}", inert(of)));
    s.row(
        "fetch",
        &[
            vec!["compose.yaml, SHA256SUMS".into(), format!("checksum {ok}")],
            source.collect(),
        ],
    );
    let images = doc.images.iter().map(|i| {
        let now = format!("{} {}", inert(&i.name), inert(&i.version));
        match &i.was {
            Some(was) if *was != i.version && i.name != "bigbrotr" => {
                format!("{now} (was {})", inert(was))
            }
            _ => now,
        }
    });
    let loose: Vec<String> = doc
        .images
        .iter()
        .filter(|i| !i.pinned)
        .map(|i| inert(&i.name))
        .collect();
    let mut groups = vec![images.collect()];
    if loose.is_empty() {
        groups.push(vec!["each pinned by digest".into()]);
    }
    s.row("images", &groups);
    if !loose.is_empty() {
        let label = if style.tty { "" } else { "images" };
        let names = format!("{} no digest: {}", style.attention(), loose.join(", "));
        s.row(label, &[vec![names]]);
    }
    s.end()
}

/// The backup, the two files and the commands that follow.
pub(crate) fn done(doc: &UpgradeDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let to = inert(doc.to.as_deref().unwrap_or_default());
    let (kept, wrote) = (
        doc.kept.as_deref().unwrap_or_default(),
        doc.wrote.as_deref().unwrap_or_default(),
    );
    // `-q` prints the first line: the two files.
    if !style.quiet {
        let backup = match &doc.backup {
            Some(b) => {
                let scheme = b.target.split_once("://").map_or("target", |(s, _)| s);
                let mut facts = vec![format!("{} {} {scheme}", b.tag, Mark::To.show(style))];
                facts.extend(b.id.clone());
                facts.extend(b.bytes_written.map(|n| format!("{} written", bytes(n))));
                facts.extend(b.elapsed_s.map(|secs| format!("{secs} s {}", style.ok())));
                facts
            }
            None => vec![format!(
                "none, because no backup target is set {}",
                style.attention()
            )],
        };
        s.row("backup", &[backup]);
    }
    let files = if doc.dry_run {
        [
            format!("would keep {kept}"),
            format!("would write {wrote} ({to})"),
        ]
    } else {
        [format!("kept {kept}"), format!("wrote {wrote} ({to})")]
    };
    s.row("compose", &[files.to_vec()]);
    if doc.dry_run {
        s.line("nothing was changed");
        to_upgrade(&mut s, doc);
        return s.end();
    }
    if style.tty {
        s.line("next:");
    }
    for command in &doc.next {
        step(&mut s, style, command, &to);
    }
    match &doc.backup {
        Some(b) => {
            let page = docs(&to, "restore#rollback");
            s.text("roll back: ", &format!("{kept} and the backup {}", b.tag));
            if style.tty {
                s.line(&format!("  {page}"));
            } else {
                s.row("docs", &[vec![page]]);
            }
        }
        None => s.text("roll back: ", "not possible, because there is no backup"),
    }
    s.end()
}

/// The question of an upgrade with no backup target.
pub(crate) fn no_way_back(style: &Style) -> String {
    format!(
        "{} no backup target is set, so this upgrade cannot be rolled back.\n",
        style.attention()
    )
}

fn to_upgrade(s: &mut Screen<'_>, doc: &UpgradeDoc) {
    for command in &doc.next {
        s.text("to upgrade: ", command);
    }
}

/// One command to run next, with what it does when that is not plain.
fn step(s: &mut Screen<'_>, style: &Style, command: &str, to: &str) {
    let [env, migrate, ..] = STEPS;
    let says = if command == env {
        vec![
            format!("(now runs {to}: deploy/, the .env block,"),
            " missing secrets, the key check)".into(),
        ]
    } else if command == migrate {
        vec!["(optional: what the migrations do)".into()]
    } else {
        Vec::new()
    };
    if !style.tty {
        let mut fields = vec![command.to_owned()];
        fields.extend((!says.is_empty()).then(|| says.concat()));
        s.row("next", &[fields]);
        return;
    }
    let first = says.first().map_or("", String::as_str);
    s.line(&format!("  {command:<width$}{first}", width = SAYS - 2));
    for more in says.iter().skip(1) {
        s.line(&format!("{:SAYS$}{more}", ""));
    }
}
