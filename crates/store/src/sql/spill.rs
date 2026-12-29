//! The groups of `bb.sighting` that do not fit the memory of a reader (docs/spec/api.md#sql-streams). A statement holds them
//! in memory, and at half of its cap the engine writes them to the disk, which takes twice the CPU. In the order of the key
//! it holds a few of them only, but a range that fits then takes twice the CPU. So a statement is asked for its rows first.

use super::statement_error;
use crate::client::Client;
use crate::{Error, IN_ORDER};

/// The bytes of the cap of a statement for each row that it can group in memory (start value): the engine takes about 80
/// for a row (measured on 26.8.73), and goes to the disk at half of the cap.
const ROW_BYTES: u64 = 170;

/// The most seconds of the question (start value), and the least that the profile of the reader allows. To plan a
/// statement the engine runs its `IN` and scalar subqueries, which its run then does again.
const SECONDS: &str = "1";

/// Whether the statement of `reader` with the text `canonical` reads so many rows that the groups of `bb.sighting` would go
/// to the disk. `false` for one that does not name it, and for one that the engine does not plan: its run says why.
pub(super) async fn spills(
    reader: &Client,
    canonical: &[u8],
    statement: &str,
) -> Result<bool, Error> {
    if !canonical.windows(NAME.len()).any(|name| name == NAME) {
        return Ok(false);
    }
    let cap: u64 = reader
        .query("SELECT toUInt64(getSetting('max_memory_usage'))")
        .fetch_one()
        .await
        .map_err(statement_error)?;
    Ok(is_over(reader, statement, cap / ROW_BYTES).await)
}

/// The view, and the table of the record behind it.
const NAME: &[u8] = b"sighting";

/// Whether `statement` reads more than `most` rows. The plan of the engine counts those of each table and of each
/// subquery, and refuses the statement before it reads one. `false` where it does not say so in `SECONDS`.
pub async fn is_over(reader: &Client, statement: &str, most: u64) -> bool {
    let plan = reader
        .clone()
        .with_setting("max_rows_to_read", most.max(1).to_string())
        .with_setting("max_execution_time", SECONDS)
        .query_raw(&format!("EXPLAIN ESTIMATE {statement}"));
    matches!(
        plan.execute().await,
        Err(clickhouse::error::Error::BadResponse(text)) if text.contains("(TOO_MANY_ROWS)")
    )
}

/// The client of a statement whose groups do not fit: it holds them in the order of the key.
pub fn in_order(reader: Client) -> Client {
    let settings = IN_ORDER.split(", ").filter_map(|s| s.split_once(" = "));
    settings.fold(reader, |reader, (name, value)| {
        reader.with_setting(name, value)
    })
}
