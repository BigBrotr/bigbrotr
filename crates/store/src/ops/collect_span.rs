//! `collect_span` computed again from the rows of `sessions` and `checks` (docs/spec/data.md#collect-span): what its views
//! write at each insert, for the rows that passed no view or whose rows here were lost.

use crate::client::Client;
use crate::{Error, ch_error};

/// Sends the `SELECT` of each view of `collect_span` over every row of its table. Rows that are there already change
/// nothing: a time is the least or the greatest one.
pub(super) async fn fill(ch: &Client) -> Result<(), Error> {
    let selects: Vec<String> = ch
        .query(
            "SELECT as_select FROM system.tables WHERE database = currentDatabase() \
             AND name IN ('collect_span_of_sessions', 'collect_span_of_checks')",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the views of collect_span"))?;
    for select in selects {
        ch.query_raw(&format!("INSERT INTO collect_span {select}"))
            .execute()
            .await
            .map_err(ch_error("fill collect_span"))?;
    }
    Ok(())
}
