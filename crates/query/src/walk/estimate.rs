//! What a read costs before it runs, held against the budget of its request (docs/spec/api.md#budget). Each number is of
//! rows, and a row that a merge has not replaced yet is one of them: it says what a read takes, and no answer gives it as
//! a number of events. So this is the one place that may count with a plain `count()` (docs/spec/data.md#exact-counts).

use super::{ESTIMATE, Reads, fix};
use crate::filter::Filter;
use crate::{ReadError, TooBroad};

/// The rows that the text index finds for `cond`. The engine counts them from the index alone, with no row read, only
/// with no cached condition.
fn found(cond: &str) -> String {
    format!(
        "SELECT count() FROM bigbrotr.events AS e WHERE {cond} \
         SETTINGS use_skip_indexes = 1, use_query_condition_cache = 0"
    )
}

impl Reads<'_> {
    /// The rows that `sql` would read. `None`: they pass the row limit of the user, and the engine, which counts them as
    /// for the read, refused the estimate itself.
    pub(super) async fn estimated(&self, sql: &str, f: &Filter) -> Result<Option<u64>, ReadError> {
        // the columns of the answer: database, table, parts, rows, marks
        match self
            .fetch_as::<(String, String, u64, u64, u64)>(
                &format!("EXPLAIN ESTIMATE {sql}"),
                f,
                ESTIMATE,
            )
            .await
        {
            Ok(rows) => Ok(Some(rows.iter().map(|r| r.3).fold(0, u64::saturating_add))),
            Err(ReadError::QueryTooBroad {
                cause: TooBroad::RowLimit(_),
                ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Adds the estimate of `sql` to the request, and gives it; past the budget, `422 query-too-broad`.
    pub(super) async fn estimate(&mut self, sql: &str, f: &Filter) -> Result<u64, ReadError> {
        match self.estimated(sql, f).await? {
            Some(rows) if self.has_room(rows) => {
                self.spent += rows;
                Ok(rows)
            }
            rows => Err(self.over(rows, fix(f))),
        }
    }

    /// The rows that a search must read for `cond`, which the text index alone answers.
    pub(super) async fn rows_to_rank(&self, cond: &str, f: &Filter) -> Result<u64, ReadError> {
        Ok(self.fetch::<u64>(&found(cond), f).await?.pop().unwrap_or(0))
    }

    /// The same for a `cond` that also reads columns; `None`: that read does not fit the request.
    pub(super) async fn rows_to_rank_with_fields(
        &mut self,
        cond: &str,
        f: &Filter,
    ) -> Result<Option<u64>, ReadError> {
        let rows = self.estimated(&found(cond), f).await?;
        let Some(rows) = rows.filter(|rows| self.has_room(*rows)) else {
            return Ok(None);
        };
        self.spent += rows;
        Ok(Some(self.rows_to_rank(cond, f).await?))
    }
}
