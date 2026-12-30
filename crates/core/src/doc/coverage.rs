//! `bigbrotr.coverage/1` (docs/spec/api.md#res-coverage): how much of the past the collected relays gave, per relay or
//! per `created_at` month, from `coverage_month` and `coverage_span`.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CountError, FailedTable, FirstCount, HistoryReach, Missing, Page, add_up};
use crate::Method;
use crate::session::Status;

use super::page::costed;
format_word!(CoverageFormat, "bigbrotr.coverage/1");
costed!(CoverageDoc: page.cost);

/// A page of the history coverage of the collected relays, per relay or per `created_at` month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CoverageDoc {
    pub format: CoverageFormat,
    pub items: CoverageItems,
    pub missing: Missing,
    /// The last insert day that the job of the coverage tables finished, `YYYY-MM-DD`; null before the first one.
    pub complete_to: Option<String>,
    /// A table of these items whose last count failed, also for some relays alone: a relay that it names can have no item
    /// or no word of a day. Null when every one is made; null with a word in `missing`
    /// while nobody can say it (docs/spec/statistics.md#failed).
    pub failed: Option<FailedTable>,
    /// Null once a day is counted.
    pub first_count: Option<FirstCount>,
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
    /// How far back history is now, not at the end of `complete_to`; only its `state` says that no older time is left to
    /// ask.
    pub history: HistoryReach,
    /// The time of the `ok` windows over that of all `windows`, which is the time asked for so far: 1.0 says that each
    /// part that was asked for was read, not that history is done. Null with no window.
    pub covered_of_asked: Option<f64>,
    /// The covered and failed windows on the `created_at` axis, merged when adjacent with the same status; a gap was
    /// never asked and is unknown.
    pub windows: Vec<Window>,
    /// The sessions of the relay that ended `refused_auth`, `refused_size` or `refused_age`, but for those that asked
    /// the present state of people alone.
    pub refused: u64,
    /// The same for each method that history asked the relay by, `neg` before `req`.
    pub methods: Vec<MethodCoverage>,
}

/// What one relay gave by one method.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MethodCoverage {
    /// `req` or `neg`.
    pub method: Method,
    /// The time of the `ok` windows over that of all `windows` of this method; null with none.
    pub covered_of_asked: Option<f64>,
    /// The covered and failed windows of this method on the `created_at` axis, merged when adjacent with the same status;
    /// a gap was never asked by it, and the other method can cover it.
    pub windows: Vec<Window>,
    /// The sessions of this method that ended `refused_auth`, `refused_size` or `refused_age`.
    pub refused: u64,
}

/// A window of `created_at` seconds, `[t_from, t_to)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Window {
    pub t_from: u64,
    pub t_to: u64,
    pub status: Status,
}

/// The collected relays of one month as given; `MonthRelays::try_from` checks that each is counted once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MonthRelayCounts {
    /// `YYYY-MM`.
    pub month: String,
    pub relays_collected: u64,
    /// Sessions cover at least 90% of the month's window for every kind not skipped, and the relay could have held
    /// the month's events.
    pub relays_covered: u64,
    /// Covered, but less; or a relay that could not have held the month.
    pub partial: u64,
    /// No covering session, and a session over the month ended `refused_auth`, `refused_size` or `refused_age`.
    pub refused: u64,
    /// No covering session, and a session over the month ended `refused` at a host pause.
    pub paused: u64,
    /// No session over the month yet, or only ones that covered nothing for another cause: counts that need these relays
    /// are unknown, not zero.
    pub not_asked: u64,
    // docs/spec/statistics.md#coverage.
    /// `relays_covered / relays_collected` weighted by the relays' events of the 3 months before; null when the
    /// collected relays have no events in those months.
    pub weighted_share: Option<f64>,
    pub low_coverage: bool,
    /// The stored events of the month (`kind_day`).
    pub events: u64,
}

/// One month whose relays add up: `relays_covered + partial + refused + paused + not_asked = relays_collected`, so no
/// relay that was never asked is left out of the count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "MonthRelayCounts", into = "MonthRelayCounts")]
pub struct MonthRelays(MonthRelayCounts);

impl Deref for MonthRelays {
    type Target = MonthRelayCounts;

    fn deref(&self) -> &MonthRelayCounts {
        &self.0
    }
}

impl From<MonthRelays> for MonthRelayCounts {
    fn from(m: MonthRelays) -> MonthRelayCounts {
        m.0
    }
}

impl TryFrom<MonthRelayCounts> for MonthRelays {
    type Error = CountError;

    fn try_from(c: MonthRelayCounts) -> Result<MonthRelays, CountError> {
        add_up(
            "relays_covered, partial, refused, paused and not_asked",
            "relays_collected",
            c.relays_collected,
            &[
                c.relays_covered,
                c.partial,
                c.refused,
                c.paused,
                c.not_asked,
            ],
        )?;
        Ok(MonthRelays(c))
    }
}
