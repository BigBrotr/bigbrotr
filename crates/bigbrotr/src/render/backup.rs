//! `backup list` (docs/spec/cli.md#backup): one row per complete backup, the latest first, with what is known of it and the
//! one to take, from `bigbrotr.backups/1`. The manifests are files of the target, so their strings pass `inert`.

use std::cmp::Reverse;

use bigbrotr_store::ops::backup::list::{Item, ListDoc, Unreadable};
use bigbrotr_store::ops::backup::proof::{BadPart, Trust};

use super::form::{Columns, DASH, Listing, bytes, count, word};
use super::inert::{inert, inert_cut};
use crate::cli::Style;

/// The widest target of the first line, and the widest tag of the table: both fit 80 columns.
const TARGET_CHARS: usize = 68;
const TAG_CHARS: usize = 20;
/// The longest name of a damaged part: a table of the record and its month are shorter.
const NAME_CHARS: usize = 32;
/// The longest version of the build that wrote a manifest that does not read.
const BUILD_CHARS: usize = 16;

/// On a terminal the target, then the table, with the command under the backup to take; in a pipe the rows alone; `-q`:
/// the ids that a restore takes.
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
        if doc.items.is_empty() && doc.unreadable.is_empty() {
            s.push_str("none is complete\n");
            return s;
        }
        let later = match doc.ahead {
            0 => String::new(),
            1 => "1 backup is".to_owned(),
            n => format!("{} backups are", count(style, n)),
        };
        if !later.is_empty() {
            s.push_str(&format!(
                "{later} later than the clock of this host. Is it behind? See date -u\n"
            ));
        }
    }
    let unreadable = |u: &Unreadable| {
        let mut row = vec![cell(&u.id, TARGET_CHARS), DASH.to_owned()];
        if style.tty {
            row.push(DASH.to_owned());
            row.push(format!("unreadable: {}", why(u)));
        } else {
            row.extend([DASH; 3].map(str::to_owned));
            row.push("unreadable".to_owned());
            row.extend([DASH; 3].map(str::to_owned));
            let build = u.bigbrotr.as_deref();
            row.push(build.map_or_else(|| DASH.to_owned(), |b| format!("bigbrotr {}", inert(b))));
        }
        (u.id.clone(), row)
    };
    let read = doc.items.iter().map(|i| {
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
            row.extend([i.bytes_written, i.pieces, i.pieces_shared].map(|n| n.to_string()));
            row.push(word(&i.trust));
            row.extend([i.proven, i.parts].map(|n| n.to_string()));
            row.push(if i.take { "take" } else { DASH }.to_owned());
            let bad = |d: &BadPart| format!("{}: {}", inert(&d.name), inert(&d.detail));
            row.push(match i.damaged.is_empty() {
                true => DASH.to_owned(),
                false => i.damaged.iter().map(bad).collect::<Vec<_>>().join("; "),
            });
        }
        (i.id.clone(), row)
    });
    let mut rows: Vec<(String, Vec<String>)> =
        read.chain(doc.unreadable.iter().map(unreadable)).collect();
    rows.sort_by_key(|(id, _)| Reverse(id.clone()));
    let rows: Vec<Vec<String>> = rows.into_iter().map(|(_, row)| row).collect();
    let columns = Columns {
        header: &["BACKUP", "TAG", "WRITTEN", "CHECK"],
        right: &[2],
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}

/// Why the manifest of a backup does not read, as far as the file says it.
pub(super) fn why(u: &Unreadable) -> String {
    match u.bigbrotr.as_deref() {
        Some(build) => format!("of bigbrotr {}, or changed", inert_cut(build, BUILD_CHARS)),
        None => "damaged".to_owned(),
    }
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
        Trust::Damaged => {
            let first = i.damaged.first().map(|d| inert_cut(&d.name, NAME_CHARS));
            let more = match i.damaged.len() {
                0 | 1 => String::new(),
                n => format!(" and {} more", n - 1),
            };
            format!("damaged: {}{more}", first.unwrap_or_default())
        }
        Trust::NotProven => "not proven yet".to_owned(),
    }
}
