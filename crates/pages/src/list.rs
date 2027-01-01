//! The one form of a list in an answer.

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct List<T> {
    /// Of the whole list; `null` where nothing counts it.
    pub total: Option<u64>,
    /// The number of the first row that stands here, from 1.
    pub first: u64,
    /// The rows that stand here.
    pub rows: Vec<T>,
    /// What to ask for as `after` to get the rows behind these; `null` at the end.
    pub next: Option<String>,
}
