//! `bigbrotr.count/1` (docs/spec/api.md#counts): an exact count of the events that match a filter, and its basis.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Cut, Missing, present};

format_word!(CountFormat, "bigbrotr.count/1");

/// Every count is exact; a count that cannot be exact inside the budget is an error, never a number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CountDoc {
    pub format: CountFormat,
    /// Null when every kind of the filter is stored at `skip`, with `missing` `{"count": "not_collected"}`.
    pub count: Option<u64>,
    pub basis: CountBasis,
    /// What the groups of `items` are; absent for the one number alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "GroupBy")]
    pub by: Option<GroupBy>,
    /// Only with `by`: each group that has an event, the oldest first, or by kind. Their counts add up to `count`. Null
    /// when `count` is.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<Vec<CountGroup>>")]
    pub items: Option<Option<Vec<CountGroup>>>,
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

/// The groups of a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    /// UTC days of `created_at`.
    Day,
    /// UTC months of `created_at`.
    Month,
    Kind,
}

/// The events of one group: of a period, or of a kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CountGroup {
    Day(DayCount),
    Kind(KindCount),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DayCount {
    /// The first day of the period, `YYYY-MM-DD`; null for the events dated after the year 9999.
    pub start: Option<String>,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindCount {
    pub kind: u16,
    pub count: u64,
}

/// How it was counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountBasis {
    /// The distinct ids of the events, whole.
    DistinctIds,
    /// The distinct keys of the locators of the path that `plan` names: `created_at`, kind, and the first bytes of the
    /// author and of the id.
    Locator,
    /// An exact statistics table.
    Statistics,
}
