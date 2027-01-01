//! `sql` (docs/spec/cli.md#sql, docs/spec/api.md#sql): the rows as they come, so the memory holds no result: off a
//! terminal one JSON object per row (JSONL), with `--json` the document `bigbrotr.sql/1`; on a terminal the line of the
//! connection, a table of at most `TABLE_ROWS` rows and the line of what ClickHouse read; with `--out` the line of the
//! file; with `--dry-run` what the statement would read.

use std::fmt::Write;
use std::io;

use bigbrotr_core::doc::{ProblemDoc, ProblemType};
use bigbrotr_store::Error;
use bigbrotr_store::sql::{
    Body, Column, Connection, Estimate, Rows, SqlAnswer, SqlDoc, Summary, Written,
};

use super::form::{Columns, DOT, bytes, count, gb_short, second, span, table, thousands};
use super::inert::inert_line;
use crate::cli::{Out, Style};

/// The most rows of a table: a terminal shows a few screens of them; a pipe or `--out` gives every row.
pub(crate) const TABLE_ROWS: usize = 1_000;

/// Prints `answer` as `out` wants it; returns the exit code. `Err`: the rows stopped coming (the connection broke).
pub(crate) async fn print(answer: SqlAnswer, out: &Out) -> Result<u8, Error> {
    let SqlAnswer { connection, body } = answer;
    let mut rows = match body {
        Body::Written(w) => {
            return Ok(out.document(&SqlDoc::written(w.clone()), |style| written(&w, style)));
        }
        Body::Estimate(e) => {
            return Ok(out.document(&SqlDoc::estimated(e.clone()), |style| {
                estimate(&connection, &e, style)
            }));
        }
        Body::Rows(rows) => rows,
    };
    let part = |text: &str| out.part(text);
    let sent = if out.json() {
        rows.document(part).await?
    } else if out.style().tty {
        print_table(&mut rows, &connection, out).await?
    } else {
        rows.json_lines(part).await?
    };
    // A closed pipe (`| head`) is the reader's choice: nothing more to say, as for every command.
    Ok(match sent {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(_) => 1,
    })
}

/// The table of the first `TABLE_ROWS` rows. Past them no row is read, and a line says how to get them all: on
/// stdout below the table, on stderr with `-q`, so a cut table never looks whole.
async fn print_table(
    rows: &mut Rows,
    connection: &Connection,
    out: &Out,
) -> Result<io::Result<()>, Error> {
    let mut shown: Vec<Vec<String>> = Vec::new();
    let mut cut = false;
    while let Some(row) = rows.next().await? {
        if shown.len() == TABLE_ROWS {
            cut = true;
            break;
        }
        // Every cell is text from the record, which strangers wrote: inert, cut to one line.
        shown.push(
            row.iter()
                .map(|c| {
                    c.text()
                        .map_or_else(|| "NULL".to_owned(), |t| inert_line(&t))
                })
                .collect(),
        );
    }
    let style = out.style();
    let mut text = table_text(connection, rows.columns(), &shown, rows.summary(), style);
    if cut {
        let note = cut_note(rows.summary());
        if style.quiet {
            out.line(&note);
        } else {
            let _ = writeln!(text, "{note}");
        }
    }
    Ok(out.part(&text))
}

/// The line of the connection, the rows aligned with the number columns to the right, then the line of the rows, the
/// time and what ClickHouse read; `-q` keeps the table only.
fn table_text(
    connection: &Connection,
    columns: &[Column],
    rows: &[Vec<String>],
    summary: &Summary,
    style: &Style,
) -> String {
    let mut s = String::new();
    if !style.quiet {
        s.push_str(&connected(connection));
    }
    if !columns.is_empty() {
        let header: Vec<String> = columns.iter().map(|c| inert_line(&c.name)).collect();
        let header: Vec<&str> = header.iter().map(String::as_str).collect();
        let right: Vec<usize> = (0..columns.len())
            .filter(|&i| columns[i].is_number())
            .collect();
        let columns = Columns {
            header: &header,
            right: &right,
            ..Columns::default()
        };
        table(&mut s, style, "", &columns, rows);
    }
    if !style.quiet {
        // The rows of the answer, which a cut table shows only in part.
        let n = summary
            .result_rows
            .unwrap_or_else(|| u64::try_from(rows.len()).unwrap_or(u64::MAX));
        let mut line = format!("{} {}", thousands(n), if n == 1 { "row" } else { "rows" });
        if let Some(ms) = summary.elapsed_ms {
            let _ = write!(line, "{DOT}{}", span(ms));
        }
        if let (Some(rows), Some(b)) = (summary.read_rows, summary.read_bytes) {
            let _ = write!(line, "{DOT}read {} rows, {}", thousands(rows), bytes(b));
        }
        let _ = writeln!(s, "{line}");
    }
    s
}

/// A statement that ClickHouse did not run, in one line: its own words with the position, without its code and the list
/// of what its grammar takes there, which `-v` prints. `None` for any other problem.
pub(super) fn failed(p: &ProblemDoc) -> Option<String> {
    if !p
        .kind
        .ends_with(&format!("#{}", ProblemType::SqlFailed.name()))
    {
        return None;
    }
    let (_, text) = p.detail.split_once("DB::Exception: ")?;
    let end = [" Expected one of: ", " (version "]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min();
    let text = &text[..end.unwrap_or(text.len())];
    let words: Vec<&str> = text.split_whitespace().collect();
    Some(inert_line(words.join(" ").trim_end_matches(['.', ' '])))
}

/// The line of the connection.
fn connected(connection: &Connection) -> String {
    let as_of = connection.data_as_of_ms.map_or_else(
        || "no data of collect yet".to_owned(),
        |ms| format!("data as of {}Z", second(ms)),
    );
    format!(
        "connected as {} to {}{DOT}profile {}{DOT}{as_of}\n",
        connection.user,
        inert_line(&connection.address),
        connection.profile
    )
}

/// What a cut table says: how many rows it shows, and the forms that give every row.
fn cut_note(summary: &Summary) -> String {
    let of = summary
        .result_rows
        .map_or_else(|| "more".to_owned(), thousands);
    format!(
        "the table shows the first {} of {of} rows: off a terminal sql prints every row as JSONL, and --out x.csv or \
         --out x.parquet writes them to a file",
        thousands(u64::try_from(TABLE_ROWS).unwrap_or(u64::MAX))
    )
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

/// What a statement would read: a row per table, then the sums, the rows that its subqueries read for the estimate,
/// the limits of the profile and, for a scan, what to add; `-q` keeps the tables and the last line. In a pipe the
/// tables have no header and the counts are bare.
fn estimate(connection: &Connection, e: &Estimate, style: &Style) -> String {
    let mut s = String::new();
    if !style.quiet {
        s.push_str(&connected(connection));
    }
    if !e.tables.is_empty() {
        let rows: Vec<Vec<String>> = e
            .tables
            .iter()
            .map(|t| {
                let mut row = vec![inert_line(&t.table)];
                row.extend([t.rows, t.parts, t.marks].map(|n| count(style, n)));
                row
            })
            .collect();
        let header = ["table", "rows", "parts", "marks"];
        let columns = Columns {
            header: &header,
            right: &[1, 2, 3],
            ..Columns::default()
        };
        table(&mut s, style, "", &columns, &rows);
    }
    if !style.quiet {
        let [rows, parts, marks] = [e.rows, e.parts, e.marks].map(|n| count(style, n));
        let _ = writeln!(
            s,
            "would read {rows} rows (parts: {parts}, marks: {marks}){DOT}the statement did not run"
        );
        if e.subquery_rows > 0 {
            let _ = writeln!(
                s,
                "its subqueries read {} rows for this estimate",
                count(style, e.subquery_rows)
            );
        }
        let _ = writeln!(
            s,
            "limits of {}: max_execution_time {} s{DOT}max_memory_usage {} GB{DOT}max_result_bytes {} GB",
            connection.profile,
            count(style, e.limits.max_time_ms / 1_000),
            gb_short(e.limits.max_memory_bytes),
            gb_short(e.limits.max_result_bytes)
        );
    }
    if e.slow {
        s.push_str("slow: add a kind and a created_at range\n");
    }
    s
}
