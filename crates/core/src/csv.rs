//! The one CSV form of a text, for every file that this program writes.

/// A text cell: always in double quotes, its quotes doubled (RFC 4180), as ClickHouse writes a String in CSV. A bare
/// cell is not its text to every reader: ClickHouse and PostgreSQL read an empty bare cell as NULL, and ClickHouse
/// drops the spaces at the ends of a bare cell; a quoted cell is read as written. A text that starts with `=`, `+`,
/// `-`, `@`, a tab or a carriage return gets a leading `'` inside the quotes, so a spreadsheet never reads it as a
/// formula (docs/spec/security.md#output).
// Not a parser: it writes the cell and reads nothing out of it.
pub fn text(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}
