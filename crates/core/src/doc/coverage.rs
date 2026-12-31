//! `bigbrotr.coverage/1`: how much of the past the collected relays gave, per relay or per `created_at` month.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{HistoryReach, Page, ReadingOutcome};
use crate::Method;

use super::page::costed;
format_word!(CoverageFormat, "bigbrotr.coverage/1");
costed!(CoverageDoc: page.cost);

/// A page of the history coverage of the collected relays, per relay or per `created_at` month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CoverageDoc {
    pub format: CoverageFormat,
    pub items: CoverageItems,
    #[serde(flatten)]
    pub page: Page,
}

/// The items of one page: all of one form, by the parameter `by`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CoverageItems {
    /// `by=relay`: one item per relay.
    Relays(Vec<RelayCoverage>),
    /// `by=month`: one item per `created_at` month.
    Months(Vec<MonthRelays>),
}

/// What one relay gave, by any method: a second that one method covered is covered, whatever came of the other one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayCoverage {
    pub relay: String,
    /// How far back the readings got; its `state` is null here, and the document of the relay has it.
    pub history: HistoryReach,
    /// The time of the `complete` windows over that of all `windows`, which is the time asked for so far: 1.0 says that
    /// each part that was asked for was read, not that history is done. Null with no window.
    pub covered_of_asked: Option<f64>,
    /// What was asked for on the `created_at` axis, the newest first, each with what came of it; of a gap nothing is known.
    pub windows: Vec<Window>,
    /// The readings of history that the relay refused.
    pub refused: u64,
    /// The same for each method that history asked the relay by, `neg` before `req`.
    pub methods: Vec<MethodCoverage>,
}

/// What one relay gave by one method.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MethodCoverage {
    /// `req` or `neg`.
    pub method: Method,
    /// The time of the `complete` windows over that of all `windows` of this method; null with none.
    pub covered_of_asked: Option<f64>,
    /// As those of the relay, by this method alone: of a gap the other one can say more.
    pub windows: Vec<Window>,
    /// The readings by this method that the relay refused.
    pub refused: u64,
}

/// A window of `created_at` seconds, `[t_from, t_to)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Window {
    pub t_from: u64,
    pub t_to: u64,
    /// `complete`: a reading got through it, for each kind that collect wants. Else a reading asked for it and ended so
    /// before it got there.
    pub outcome: ReadingOutcome,
}

/// The collected relays of one month.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonthRelays {
    /// `YYYY-MM`.
    pub month: String,
    /// The relays that collect read since the month began.
    pub relays_collected: u64,
    /// Those of them whose readings got through at least 90% of the month for each kind that collect wants. Of the others
    /// a count of the month is unknown, not zero.
    pub relays_covered: u64,
    /// Fewer than 80% of them covered it.
    pub low_coverage: bool,
}
