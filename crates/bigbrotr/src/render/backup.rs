//! `backup list` (docs/spec/cli.md#backup): one row per complete backup, newest first, from
//! `bigbrotr.backups/1`. The manifests are files of the target, so their strings pass `inert`.

use bigbrotr_store::ops::backup::list::ListDoc;

use super::form::{Columns, DASH, Listing, bytes, count};
use super::inert::inert_cut;
use crate::cli::Style;

/// The widest target of the first line, and the widest tag of the table: both fit 80 columns.
const TARGET_CHARS: usize = 68;
const TAG_CHARS: usize = 20;

/// On a terminal the target, then the table; in a pipe the rows alone; `-q`: the ids.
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
                row.extend([i.pieces, i.pieces_shared].map(|n| count(style, n)));
                row.push(format!("{} of {}", i.verified_partitions, i.partitions));
            } else {
                row.extend(
                    [
                        i.bytes_written,
                        i.pieces,
                        i.pieces_shared,
                        i.verified_partitions,
                        i.partitions,
                    ]
                    .map(|n| n.to_string()),
                );
            }
            row
        })
        .collect();
    let header = ["BACKUP", "TAG", "WRITTEN", "PIECES", "SHARED", "VERIFIED"];
    let columns = Columns {
        header: &header,
        right: &[2, 3, 4],
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}
