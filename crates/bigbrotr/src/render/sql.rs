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

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{ProblemDoc, ProblemType};
    use bigbrotr_store::sql::{
        Column, Connection, Estimate, Limits, Summary, TableEstimate, Written,
    };

    use super::{cut_note, estimate, table_text, written};
    use crate::cli::Style;
    use crate::render::problem;

    const TERMINAL: Style = Style {
        tty: true,
        color: false,
        quiet: false,
        detail: false,
        cite: false,
        width: 80,
    };
    const PIPE: Style = Style {
        tty: false,
        color: false,
        quiet: false,
        detail: false,
        cite: false,
        width: 80,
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

    // Property: the estimate on a terminal is the line of the connection, a row per table with the numbers to the
    // right, the sums, the rows of the subqueries, the three limits by the names of their settings, and the line that
    // names what to add; a statement that reads no stored row has no table, no line of subqueries and no last line;
    // `-q` keeps the tables and the last line; a pipe gets bare numbers and no header. Source of truth: the example of
    // docs/spec/cli.md#sql, and the profile of docs/spec/api.md#sql-limits (600 s, 4 GB, 1 GB).
    #[test]
    fn estimate_of_a_statement() {
        let table = |table: &str, parts, rows, marks| TableEstimate {
            table: table.into(),
            parts,
            rows,
            marks,
        };
        let limits = Limits {
            max_time_ms: 600_000,
            max_memory_bytes: 4_000_000_000,
            max_result_bytes: 1_000_000_000,
        };
        let scan = Estimate {
            tables: vec![
                table("bigbrotr.events", 41, 433_120_004, 52_880),
                table("bigbrotr.relays", 1, 2_841, 1),
            ],
            parts: 42,
            rows: 433_122_845,
            marks: 52_881,
            subquery_rows: 5_682,
            slow: true,
            limits: limits.clone(),
        };
        let want = "connected as reader to clickhouse:8123 · profile bb_reader · data as of 2027-05-13 08:00:04Z\n\
                    table            rows         parts  marks\n\
                    bigbrotr.events  433,120,004     41  52,880\n\
                    bigbrotr.relays        2,841      1       1\n\
                    would read 433,122,845 rows (parts: 42, marks: 52,881) · the statement did not run\n\
                    its subqueries read 5,682 rows for this estimate\n\
                    limits of bb_reader: max_execution_time 600 s · max_memory_usage 4 GB · max_result_bytes 1 GB\n\
                    slow: add a kind and a created_at range\n";
        assert_eq!(estimate(&connection(), &scan, &TERMINAL), want);
        let quiet = Style {
            quiet: true,
            ..TERMINAL
        };
        let lines: Vec<&str> = want.lines().collect();
        assert_eq!(
            estimate(&connection(), &scan, &quiet),
            format!("{}\n{}\n", lines[1..4].join("\n"), lines[7])
        );
        let pipe = estimate(&connection(), &scan, &PIPE);
        assert!(
            pipe.contains("\nbigbrotr.events\t433120004\t41\t52880\nbigbrotr.relays\t2841\t1\t1\nwould read 433122845 ")
                && !pipe.contains("table"),
            "{pipe}"
        );
        let nothing = Estimate {
            tables: Vec::new(),
            parts: 0,
            rows: 0,
            marks: 0,
            subquery_rows: 0,
            slow: false,
            limits,
        };
        assert_eq!(
            estimate(&connection(), &nothing, &TERMINAL),
            format!(
                "{}\nwould read 0 rows (parts: 0, marks: 0) · the statement did not run\n{}\n",
                lines[0], lines[6]
            )
        );
    }

    // Property: the text of a failed statement is one line with the position and with no grammar of ClickHouse, which
    // `-v` prints; an answer of another form is printed whole. Source of truth: the errors that ClickHouse 26.8 gave to
    // these statements, and docs/spec/cli.md#sql.
    #[test]
    fn failed_statement_is_one_line() {
        let of = |detail: &str| {
            let fix = vec!["change the statement".to_owned()];
            ProblemDoc::new(
                ProblemType::SqlFailed,
                "the statement failed".into(),
                detail.into(),
                fix,
            )
        };
        let end = "(version 26.8.73.10 (official build))";
        for (detail, line) in [
            (
                format!(
                    "Code: 62. DB::Exception: Syntax error: failed at position 16 (x) (line 3, col 2): x\n y. Expected \
                     one of: token, Comma, FROM, end of query. (SYNTAX_ERROR) {end}"
                ),
                "Syntax error: failed at position 16 (x) (line 3, col 2): x y",
            ),
            (
                format!(
                    "Code: 47. DB::Exception: Unknown expression identifier `nope` in scope SELECT nope. \
                     (UNKNOWN_IDENTIFIER) {end}"
                ),
                "Unknown expression identifier `nope` in scope SELECT nope. (UNKNOWN_IDENTIFIER)",
            ),
        ] {
            let p = of(&detail);
            let fix = if line.starts_with("Syntax") {
                ""
            } else {
                "ways forward:\n    change the statement\n"
            };
            assert_eq!(problem(&p, &TERMINAL), format!("error: {line}\n{fix}"));
            let whole = Style {
                detail: true,
                ..TERMINAL
            };
            assert!(problem(&p, &whole).contains(&detail), "{detail}");
        }
        let other = problem(&of("the answer is no row"), &TERMINAL);
        assert_eq!(
            other,
            "error: the statement failed\nthe answer is no row\nways forward:\n    change the statement\n"
        );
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
        let short = problem(&p, &TERMINAL);
        assert_eq!(
            short,
            "error: Cannot parse string 'ab\\u{001b}]0;PWNED\\u{0007}\\u{001b}[2J\\u{001b}]52;c;eA==\\u{0007}\\u{202e}' \
             as UInt64 second line\nways forward:\n    fix \\u{001b}[31m\n"
        );
        let detail = Style {
            detail: true,
            ..TERMINAL
        };
        let text = problem(&p, &detail);
        assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
        assert_eq!(
            text,
            "error: the statement failed\nCode: 6. DB::Exception: Cannot parse string \
             'ab\\u{001b}]0;PWNED\\u{0007}\\u{001b}[2J\\u{001b}]52;c;eA==\\u{0007}\\u{202e}' as UInt64\nsecond line\n\
             ways forward:\n    fix \\u{001b}[31m\n"
        );
    }
}
