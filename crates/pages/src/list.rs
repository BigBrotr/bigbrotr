//! The one form of a list in an answer.

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct List<T> {
    /// Of the whole list; `null` where nothing counts it.
    pub total: Option<u64>,
    /// `total` can be too high by some events that are stored twice for a while; left out where it is exact.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
    /// The number of the first row that stands here, from 1.
    pub first: u64,
    /// The rows that stand here.
    pub rows: Vec<T>,
    /// What to ask for as `after` to get the rows behind these; `null` at the end.
    pub next: Option<String>,
}
