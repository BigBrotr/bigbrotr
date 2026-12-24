//! `backup list` (docs/spec/cli.md#backup): one row per complete backup, newest first, with what is known of it and the
//! one to take, from `bigbrotr.backups/1`. The manifests are files of the target, so their strings pass `inert`.

use bigbrotr_store::ops::backup::list::{Item, ListDoc};
use bigbrotr_store::ops::backup::proof::Trust;

use super::form::{Columns, DASH, Listing, bytes, count, word};
use super::inert::{inert, inert_cut};
use crate::cli::Style;

/// The widest target of the first line, and the widest tag of the table: both fit 80 columns.
const TARGET_CHARS: usize = 68;
const TAG_CHARS: usize = 20;

/// On a terminal the target, then the table, with the command under the backup to take; in a pipe the rows alone; `-q`:
/// the ids.
pub(crate) fn list(doc: &ListDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    let cell = |text: &str, max: usize| inert_cut(text, if style.tty { max } else { usize::MAX });
    if style.quiet {
        for i in &doc.items {
            s.push_str(&cell(&i.id, usize::MAX));
            s.push('\n');
        }
        return s;
    }
    if style.tty && listing.first() {
        s = format!("backups at {}\n", cell(&doc.target, TARGET_CHARS));
        if doc.items.is_empty() {
            s.push_str("none is complete\n");
            return s;
        }
    }
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|i| {
            let mut row = vec![
                cell(&i.id, TARGET_CHARS),
                i.tag
                    .as_deref()
                    .map_or_else(|| DASH.to_owned(), |t| cell(t, TAG_CHARS)),
            ];
            if style.tty {
                row.push(bytes(i.bytes_written));
                row.push(known(i, style));
                if i.take {
                    let id = cell(&i.id, usize::MAX);
                    row.push(format!(
                        "take this one: bigbrotr restore {id} --confirm={id}"
                    ));
                }
            } else {
                row.push(i.bytes_written.to_string());
                row.push(word(&i.trust));
                row.extend([i.proven, i.parts].map(|n| n.to_string()));
                row.push(match i.damaged.is_empty() {
                    true => DASH.to_owned(),
                    false => damaged(i, usize::MAX),
                });
                row.push(if i.take { "take" } else { DASH }.to_owned());
            }
            row
        })
        .collect();
    let columns = Columns {
        header: &["BACKUP", "TAG", "WRITTEN", "CHECK"],
        right: &[2],
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}

/// `proven`, `proven in part: 12 of 112`, `damaged: events March 2026` or `not proven yet` (docs/spec/deploy.md#proofs).
fn known(i: &Item, style: &Style) -> String {
    match i.trust {
        Trust::Proven => "proven".to_owned(),
        Trust::InPart => format!(
            "proven in part: {} of {}",
            count(style, i.proven),
            count(style, i.parts)
        ),
        Trust::Damaged => format!("damaged: {}", damaged(i, 1)),
        Trust::NotProven => "not proven yet".to_owned(),
    }
}

/// The first `shown` damaged parts in words, and how many more there are.
fn damaged(i: &Item, shown: usize) -> String {
    let names: Vec<String> = i
        .damaged
        .iter()
        .take(shown)
        .map(|d| inert(&d.name))
        .collect();
    let names = names.join(", ");
    match i.damaged.len().saturating_sub(shown) {
        0 => names,
        n => format!("{names} and {n} more"),
    }
}
