//! `sql` (docs/spec/cli.md#sql, docs/spec/api.md#sql): the rows as they come, so the memory holds no result: off a
//! terminal one JSON object per row (JSONL), with `--json` the document `bigbrotr.sql/1`; on a terminal the line of the
//! connection, a table of at most `TABLE_ROWS` rows and the line of what ClickHouse read; with `--out` the line of the
//! file.

use std::fmt::Write;
use std::io;

use bigbrotr_store::Error;
use bigbrotr_store::sql::{Body, Column, Connection, Rows, SqlAnswer, SqlDoc, Summary, Written};

use super::form::{DOT, bytes, count, second, span, table, thousands};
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
        let as_of = connection.data_as_of_ms.map_or_else(
            || "no epoch of collect yet".to_owned(),
            |ms| format!("data as of {}Z", second(ms)),
        );
        let _ = writeln!(
            s,
            "connected as {} to {}{DOT}profile {}{DOT}{as_of}",
            connection.user,
            inert_line(&connection.address),
            connection.profile
        );
    }
    if !columns.is_empty() {
        let header: Vec<String> = columns.iter().map(|c| inert_line(&c.name)).collect();
        let header: Vec<&str> = header.iter().map(String::as_str).collect();
        let right: Vec<usize> = (0..columns.len())
            .filter(|&i| columns[i].is_number())
            .collect();
        table(&mut s, style, "", &header, &right, rows);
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

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{ProblemDoc, ProblemType};
    use bigbrotr_store::sql::{Column, Connection, Summary, Written};

    use super::{cut_note, table_text, written};
    use crate::cli::Style;
    use crate::render::problem;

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

    fn connection() -> Connection {
        Connection {
            user: "reader",
            address: "clickhouse:8123".into(),
            profile: "bb_reader",
            data_as_of_ms: Some(1_810_195_204_000),
        }
    }

    fn summary(result_rows: u64) -> Summary {
        Summary {
            elapsed_ms: Some(310),
            read_rows: Some(1_430_000),
            read_bytes: Some(41_200_000),
            result_rows: Some(result_rows),
        }
    }

    /// The columns of the example of docs/spec/cli.md#sql, and a content that strangers wrote.
    fn columns() -> Vec<Column> {
        [
            ("kind", "UInt16"),
            ("level", "Enum8('meta' = 10, 'lean' = 20, 'full' = 30)"),
            ("events", "UInt64"),
            ("content", "Nullable(String)"),
        ]
        .into_iter()
        .map(|(name, kind)| Column {
            name: name.into(),
            kind: kind.into(),
        })
        .collect()
    }

    /// Three rows as `table` makes them: each cell inert (a line end, an escape and a right-to-left override as
    /// visible escapes), NULL as `NULL`.
    fn rows() -> Vec<Vec<String>> {
        [
            ["7", "full", "781442", "é\\u{000a}\\u{001b}[2J\\u{202e}x"],
            ["1", "full", "402118", "NULL"],
            ["9735", "lean", "88310", "plain"],
        ]
        .into_iter()
        .map(|r| r.into_iter().map(str::to_owned).collect())
        .collect()
    }

    // Property: on a terminal the line of the connection (user, address, profile, W), the columns aligned with the
    // number columns to the right, then the rows, the time and what ClickHouse read; `-q` keeps the table only.
    // Source of truth: the example of docs/spec/cli.md#sql and `date -u -d @1810195204` = 2027-05-13 08:00:04.
    #[test]
    fn table_on_a_terminal() {
        let want = "connected as reader to clickhouse:8123 · profile bb_reader · data as of 2027-05-13 08:00:04Z\n\
                    kind  level  events  content\n   \
                       7  full   781442  é\\u{000a}\\u{001b}[2J\\u{202e}x\n   \
                       1  full   402118  NULL\n\
                    9735  lean    88310  plain\n\
                    3 rows · 0.3 s · read 1,430,000 rows, 41 MB\n";
        let text = table_text(&connection(), &columns(), &rows(), &summary(3), &TERMINAL);
        assert_eq!(text, want);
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
        assert_eq!(
            table_text(&connection(), &columns(), &rows(), &summary(3), &quiet),
            table
        );
    }

    // Property: a cut table counts the rows of the answer, not the rows it shows, and its note names the shown rows,
    // the total and the forms that give every row. Source of truth: docs/spec/cli.md#sql (the table shows the first
    // 1,000 rows).
    #[test]
    fn cut_table_says_so() {
        let text = table_text(
            &connection(),
            &columns(),
            &rows(),
            &summary(2_345_678),
            &TERMINAL,
        );
        assert!(
            text.ends_with("2,345,678 rows · 0.3 s · read 1,430,000 rows, 41 MB\n"),
            "{text}"
        );
        assert_eq!(
            cut_note(&summary(2_345_678)),
            "the table shows the first 1,000 of 2,345,678 rows: off a terminal sql prints every row as JSONL, and \
             --out x.csv or --out x.parquet writes them to a file"
        );
    }

    // Property: with `--out` the text is the line of the file, never the rows. Source of truth: docs/spec/cli.md#sql
    // (`--out` writes the rows to a file) and docs/spec/cli.md#output (counts with separators on a terminal, bare in
    // a pipe).
    #[test]
    fn written_file() {
        let out = Written {
            path: "x.parquet".into(),
            rows: 10_000,
            bytes: 1_234_567,
        };
        assert_eq!(
            written(&out, &TERMINAL),
            "wrote 10,000 rows to x.parquet · 1.2 MB\n"
        );
        assert_eq!(written(&out, &PIPE), "x.parquet\t10000\t1234567\n");
    }

    // Property: the text of a failed statement shows the bytes that ClickHouse copied into its error inert: no
    // escape, bell or bidirectional control reaches the terminal, and the lines of the detail stay lines. Hostile: an
    // OSC title, a CSI clear and an OSC 52 clipboard write in a content, as `toUInt64(content)` quotes it. Source of
    // truth: docs/spec/security.md#output and the inert rule of `render::inert`.
    #[test]
    fn failed_statement_is_inert() {
        let detail = "Code: 6. DB::Exception: Cannot parse string 'ab\u{1b}]0;PWNED\u{7}\u{1b}[2J\u{1b}]52;c;eA==\u{7}\
                      \u{202e}' as UInt64\nsecond line";
        let p = ProblemDoc::new(
            ProblemType::SqlFailed,
            "the statement failed".into(),
            detail.into(),
            vec!["fix \u{1b}[31m".into()],
        );
        let text = problem(&p, &TERMINAL);
        assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
        assert_eq!(
            text,
            "error: the statement failed\nCode: 6. DB::Exception: Cannot parse string \
             'ab\\u{001b}]0;PWNED\\u{0007}\\u{001b}[2J\\u{001b}]52;c;eA==\\u{0007}\\u{202e}' as UInt64\nsecond line\n  \
             fix \\u{001b}[31m\n"
        );
    }
}
