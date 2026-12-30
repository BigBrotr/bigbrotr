//! What `compare` adds to an item of a statistic (docs/spec/api.md#res-stats, "As a file, and against another period").

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The period that an item stands against. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Compare {
    /// The day, week or month before.
    Previous,
    /// The same period one year before.
    Year,
}

impl Compare {
    pub fn as_str(self) -> &'static str {
        match self {
            Compare::Previous => "previous",
            Compare::Year => "year",
        }
    }
}

/// `params` of a question whose one read parameter is `compare`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompareParams {
    /// Absent when no comparison was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Compare")]
    pub compare: Option<Compare>,
}

/// An item against the one with the same key in another period: its keys are there only when `compare` asks for them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Against<C> {
    /// The period and the values of the other item. Null when there is none. An item that only the other period has is in
    /// no answer: the request of that period names it.
    pub compared: Option<C>,
    /// The relative change of the number that stands for the question, signed: from 0.16 to 0.14 it is -0.125. Null when
    /// one of the two periods has not ended, there is no other item, or the other value is 0.
    pub change: Option<f64>,
    /// Whether the change can be that of the collector and not of the network: one of the two periods has low coverage, or
    /// none that is known, or their shares of covered relays differ by more than 5 points. False where the calendar has no
    /// other period.
    pub coverage_changed: bool,
}
