//! The small tables that views of `sessions` and `checks` write at each insert (docs/spec/data.md#collect-span,
//! #session-span), computed again from the rows of the two: for the rows that passed no view or whose rows here were lost.

use super::bulk;
use crate::{Error, ch_error};

/// The tables. A view of one is named `<table>_of_<its source>`.
pub(super) const TABLES: [&str; 2] = ["collect_span", "session_span"];

/// Sends the `SELECT` of each of their views over every row of its source. Rows that are there already change nothing: a
/// value is the least or the greatest one, or a set. Under the limits of a job, and `sessions` one month of its key at a
/// time: the windows of all sessions together grow with the record, and their sum fails at that limit, also with its spill.
pub(super) async fn fill(ch: &crate::client::Client) -> Result<(), Error> {
    let ch = &bulk::limited(ch);
    let months: Vec<u32> = ch
        .query("SELECT DISTINCT toYYYYMM(started, 'UTC') AS month FROM sessions ORDER BY month")
        .fetch_all()
        .await
        .map_err(ch_error("read the months of sessions"))?;
    let months: Vec<String> = months
        .iter()
        .map(|m| format!("{{'sessions': 'toYYYYMM(started, \\'UTC\\') = {m}'}}"))
        .collect();
    for table in TABLES {
        let selects: Vec<(String, bool)> = ch
            .query(
                "SELECT as_select, toBool(endsWith(name, '_of_sessions')) FROM system.tables \
                 WHERE database = currentDatabase() AND engine = 'MaterializedView' AND startsWith(name, ?)",
            )
            .bind(format!("{table}_of_"))
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the views of {table}")))?;
        for (select, is_of_sessions) in selects {
            let insert = format!("INSERT INTO {table} {select}");
            let inserts = match is_of_sessions {
                true => months
                    .iter()
                    .map(|m| format!("{insert} SETTINGS additional_table_filters = {m}"))
                    .collect(),
                false => vec![insert],
            };
            for insert in inserts {
                ch.query_raw(&insert)
                    .execute()
                    .await
                    .map_err(ch_error(format!("fill {table}")))?;
            }
        }
    }
    Ok(())
}
