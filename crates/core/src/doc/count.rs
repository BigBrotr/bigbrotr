//! `bigbrotr.count/1` (docs/spec/api.md#counts): an exact count of the events that match a filter, and its basis.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Cut, Missing};

format_word!(CountFormat, "bigbrotr.count/1");

/// Every count is exact; a count that cannot be exact inside the budget is an error, never a number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CountDoc {
    pub format: CountFormat,
    /// Null when every kind of the filter is stored at `skip`, with `missing` `{"count": "not_collected"}`.
    pub count: Option<u64>,
    pub basis: CountBasis,
    // A count from a statistics table says how complete it is and carries its cut; a key range has neither.
    /// The last insert day that the job finished; only with a statistics table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub complete_to: Option<String>,
    /// Only with a statistics table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Cut")]
    pub cut: Option<Cut>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip`; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    pub missing: Missing,
    /// The read path the plan chose.
    pub plan: String,
    pub as_of_ms: i64,
}

/// How it was counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountBasis {
    /// The distinct ids on the key range of the path that `plan` names.
    DistinctIds,
    /// An exact statistics table.
    Statistics,
}
