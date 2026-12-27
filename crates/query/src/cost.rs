//! What an answer cost (docs/spec/api.md#cost): the rows that the engine read for it and its time.

use std::fmt::Debug;

use bigbrotr_core::doc::{Cost, Costed};
use serde::Serialize;

use crate::kept::Rests;
use crate::{Budget, Query, ReadError, RowCount};

/// The document that `read` makes inside `budget` for the caller of `q`, with what it cost. The future of a whole read is large, and each
/// future around it would hold it again on the stack: it goes into a box.
pub(crate) fn costed<D: Costed>(
    q: &Query,
    budget: Budget,
    read: impl Future<Output = Result<D, ReadError>>,
) -> impl Future<Output = Result<D, ReadError>> {
    let read = Box::pin(read);
    let is_told = q.is_told_rows();
    async move {
        let (doc, rows, took) = RowCount::measured(budget.max_rows_to_read, read).await;
        let mut doc = doc?;
        *doc.cost_mut() = Cost {
            rows: is_told.then_some(rows),
            ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
        };
        Ok(doc)
    }
}

/// `costed` of a document that rests on closed insert days alone: the core may have it from another caller of `asked`
/// (`Query::kept`), and then it cost nothing.
pub(crate) fn answered<'q, D>(
    q: &'q Query,
    asked: impl Debug + 'q,
    budget: Budget,
    read: impl Future<Output = Result<D, ReadError>> + 'q,
) -> impl Future<Output = Result<D, ReadError>> + 'q
where
    D: Costed + Clone + Serialize + Send + Sync + 'static,
{
    costed(q, budget, q.kept(asked, Rests::OnClosedDays, budget, read))
}
