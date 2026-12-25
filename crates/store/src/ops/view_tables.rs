//! The small tables that views of `sessions` and `checks` write at each insert (docs/spec/data.md#collect-span,
//! #session-span), computed again from the rows of the two: for the rows that passed no view or whose rows here were lost.

use crate::{Error, ch_error};

/// The tables. A view of one is named `<table>_of_<its source>`.
pub(super) const TABLES: [&str; 2] = ["collect_span", "session_span"];

/// Sends the `SELECT` of each of their views over every row of its source. Rows that are there already change nothing: a
/// value is the least or the greatest one, or a set.
pub(super) async fn fill(ch: &clickhouse::Client) -> Result<(), Error> {
    for table in TABLES {
        let selects: Vec<String> = ch
            .query(
                "SELECT as_select FROM system.tables WHERE database = currentDatabase() \
                 AND engine = 'MaterializedView' AND startsWith(name, ?)",
            )
            .bind(format!("{table}_of_"))
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the views of {table}")))?;
        for select in selects {
            ch.query_raw(&format!("INSERT INTO {table} {select}"))
                .execute()
                .await
                .map_err(ch_error(format!("fill {table}")))?;
        }
    }
    Ok(())
}
