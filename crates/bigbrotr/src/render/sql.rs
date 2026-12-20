//! `sql` (docs/spec/cli.md#sql, docs/spec/api.md#sql): on a terminal the line of the connection, the rows as a table
//! and the line of what ClickHouse read; off a terminal one JSON object per row (JSONL); with `--out` the line of the
//! file.

use std::fmt::Write;

use bigbrotr_store::sql::{SqlDoc, Written, text as cell_text};

use super::form::{DOT, bytes, count, second, span, table, thousands};
use super::inert::inert_line;
use crate::cli::Style;

/// The text of `doc` for `style`.
pub(crate) fn text(doc: &SqlDoc, style: &Style) -> String {
    if let Some(out) = &doc.out {
        return written(out, style);
    }
    if !style.tty {
        return json_lines(doc);
    }
    let mut s = String::new();
    let c = &doc.connection;
    if !style.quiet {
        let as_of = c.data_as_of_ms.map_or_else(
            || "no epoch of collect yet".to_owned(),
            |ms| format!("data as of {}Z", second(ms)),
        );
        let _ = writeln!(
            s,
            "connected as {} to {}{DOT}profile {}{DOT}{as_of}",
            c.user,
            inert_line(&c.address),
            c.profile
        );
    }
    let items = &doc.items;
    if !items.columns.is_empty() {
        let header: Vec<String> = items.columns.iter().map(|c| inert_line(&c.name)).collect();
        let header: Vec<&str> = header.iter().map(String::as_str).collect();
        let right: Vec<usize> = (0..items.columns.len())
            .filter(|&i| items.columns[i].is_number())
            .collect();
        // Every cell is text from the record, which strangers wrote: inert, cut to one line.
        let rows: Vec<Vec<String>> = items
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|v| cell_text(v).map_or_else(|| "NULL".to_owned(), |t| inert_line(&t)))
                    .collect()
            })
            .collect();
        table(&mut s, style, "", &header, &right, &rows);
    }
    if !style.quiet {
        let n = u64::try_from(items.rows.len()).unwrap_or(u64::MAX);
        let mut line = format!("{} {}", thousands(n), if n == 1 { "row" } else { "rows" });
        let sum = &doc.summary;
        if let Some(ms) = sum.elapsed_ms {
            let _ = write!(line, "{DOT}{}", span(ms));
        }
        if let (Some(rows), Some(b)) = (sum.read_rows, sum.read_bytes) {
            let _ = write!(line, "{DOT}read {} rows, {}", thousands(rows), bytes(b));
        }
        let _ = writeln!(s, "{line}");
    }
    s
}

/// One object per row, its keys the columns in their order, every character outside ASCII as a JSON escape: the same
/// objects as the items of `--json`, and bytes that the ASCII form of a text for people leaves as they are
/// (`render::ascii`, applied when the locale is not UTF-8).
fn json_lines(doc: &SqlDoc) -> String {
    let mut s = String::new();
    for object in doc.items.objects() {
        let line = serde_json::to_string(&object).unwrap_or_default();
        for c in line.chars() {
            if c.is_ascii() {
                s.push(c);
            } else {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(s, "\\u{unit:04x}");
                }
            }
        }
        s.push('\n');
    }
    s
}

/// `wrote 10,000 rows to x.parquet · 1.2 MB`; in a pipe the path, the rows and the bytes, tab-separated.
fn written(out: &Written, style: &Style) -> String {
    let path = inert_line(&out.path);
    if style.tty {
        format!(
            "wrote {} rows to {path}{DOT}{}\n",
            thousands(out.rows),
            bytes(out.bytes)
        )
    } else {
        format!(
            "{path}\t{}\t{}\n",
            count(style, out.rows),
            count(style, out.bytes)
        )
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::sql::{Column, Connection, Items, SqlDoc, SqlFormat, Summary, Written};
    use serde_json::{Value, json};

    use super::text;
    use crate::cli::Style;
    use crate::render::ascii;

    const TERMINAL: Style = Style {
        tty: true,
        color: false,
        quiet: false,
    };
    const PIPE: Style = Style {
        tty: false,
        color: false,
        quiet: false,
    };

    /// Three rows of the example of docs/spec/cli.md#sql, one with a content that strangers wrote: a line end, an
    /// escape byte, a right-to-left override and non-ASCII, and one with NULL.
    fn doc(out: Option<Written>) -> SqlDoc {
        let column = |name: &str, kind: &str| Column {
            name: name.into(),
            kind: kind.into(),
        };
        SqlDoc {
            format: SqlFormat::V1,
            ok: true,
            items: Items {
                columns: vec![
                    column("kind", "UInt16"),
                    column("level", "Enum8('meta' = 10, 'lean' = 20, 'full' = 30)"),
                    column("events", "UInt64"),
                    column("content", "Nullable(String)"),
                ],
                rows: vec![
                    vec![
                        json!(7),
                        json!("full"),
                        json!("781442"),
                        json!("é\n\u{1b}[2J\u{202e}x"),
                    ],
                    vec![json!(1), json!("full"), json!("402118"), Value::Null],
                    vec![json!(9735), json!("lean"), json!("88310"), json!("plain")],
                ],
            },
            next: None,
            out,
            connection: Connection {
                user: "reader",
                address: "clickhouse:8123".into(),
                profile: "bb_reader",
                data_as_of_ms: Some(1_810_195_204_000),
            },
            summary: Summary {
                elapsed_ms: Some(310),
                read_rows: Some(1_430_000),
                read_bytes: Some(41_200_000),
                result_rows: Some(3),
            },
        }
    }

    // Property: on a terminal the line of the connection (user, address, profile, W), the columns aligned with the
    // number columns to the right, every cell inert (a line end, an escape and a bidirectional control as visible
    // escapes), NULL as `NULL`, then the rows, the time and what ClickHouse read; `-q` keeps the table only. Source
    // of truth: the example of docs/spec/cli.md#sql, the inert rule of docs/spec/security.md#output, and
    // `date -u -d @1810195204` = 2027-05-13 08:00:04.
    #[test]
    fn table_on_a_terminal() {
        let want = "connected as reader to clickhouse:8123 · profile bb_reader · data as of 2027-05-13 08:00:04Z\n\
                    kind  level  events  content\n   \
                       7  full   781442  é\\u{000a}\\u{001b}[2J\\u{202e}x\n   \
                       1  full   402118  NULL\n\
                    9735  lean    88310  plain\n\
                    3 rows · 0.3 s · read 1,430,000 rows, 41 MB\n";
        assert_eq!(text(&doc(None), &TERMINAL), want);
        let quiet = Style {
            quiet: true,
            ..TERMINAL
        };
        let table: String = want
            .lines()
            .skip(1)
            .take(4)
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(text(&doc(None), &quiet), table);
    }

    // Property: off a terminal each row is one JSON object, the same objects as the items of `--json`, with the keys in
    // the order of the columns, and every byte ASCII, so the ASCII form of a non-UTF-8 locale changes nothing.
    // Source of truth: docs/spec/api.md#sql ("JSONL off a terminal") and the document of the same rows.
    #[test]
    fn json_lines_off_a_terminal() {
        let doc = doc(None);
        let lines = text(&doc, &PIPE);
        assert!(lines.is_ascii());
        assert_eq!(ascii(&lines), lines);
        let objects: Vec<Value> = lines
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            Value::Array(objects),
            serde_json::to_value(&doc).unwrap()["items"]
        );
        assert!(
            lines.starts_with(r#"{"kind":7,"level":"full","events":"781442","content":"\u00e9\n"#),
            "{lines}"
        );
    }

    // Property: with `--out` the text is the line of the file, never the rows. Source of truth: docs/spec/cli.md#sql
    // (`--out` writes the rows to a file) and docs/spec/cli.md#output (counts with separators on a terminal, bare in
    // a pipe).
    #[test]
    fn written_file() {
        let doc = doc(Some(Written {
            path: "x.parquet".into(),
            rows: 10_000,
            bytes: 1_234_567,
        }));
        assert_eq!(
            text(&doc, &TERMINAL),
            "wrote 10,000 rows to x.parquet · 1.2 MB\n"
        );
        assert_eq!(text(&doc, &PIPE), "x.parquet\t10000\t1234567\n");
    }
}
