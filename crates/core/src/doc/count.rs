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
    /// What the groups of `items` are; absent for the one number alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "GroupBy")]
    pub by: Option<GroupBy>,
    /// Only with `by`, and not when `count` is null: each group that has an event, the oldest first, or by kind. Their
    /// counts add up to `count`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<CountGroup>")]
    pub items: Option<Vec<CountGroup>>,
    // A count from a statistics table says how complete it is and carries its cut; any other has neither.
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
    // docs/spec/security.md#public-mode.
    /// The restricted kinds that the filter can match and that the count leaves out, stored or not, because the request
    /// has no token; `[]` with one.
    pub restricted_kinds: Vec<u16>,
    pub missing: Missing,
    /// The read path the plan chose.
    pub plan: String,
    pub as_of_ms: i64,
}

/// The groups of a count. A closed list.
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
    // before `Day`, which reads an object with no `start`
    Kind(KindCount),
    Day(DayCount),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DayCount {
    /// The first day of the period, `YYYY-MM-DD`; null for the events dated after the year 9999.
    pub start: Option<String>,
    /// The events of the period.
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindCount {
    /// The kind number.
    pub kind: u16,
    /// The events of the kind.
    pub count: u64,
}

/// How it was counted. An open list.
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
