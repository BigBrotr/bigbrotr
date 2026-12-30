//! The headline numbers (docs/spec/statistics.md#headline-log), and `bigbrotr.stats.summary/1`: what this installation
//! showed of them, and when (docs/spec/api.md#res-stats-summary).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};

use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

// In the order of the list of docs/spec/statistics.md#headline-log.
/// A number that the job writes down after each closed insert day. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Headline {
    EventsTotal,
    ReceivedBytesTotal,
    EventsOnRelaysTotal,
    AuthorsTotal,
    AuthorsOneEvent,
    OneTimeKeys,
    EventsDay,
    EventsMonth,
    AuthorsDay,
    AuthorsWeek,
    AuthorsMonth,
    AuthorsNewMonth,
    AuthorsTwoDaysMonth,
    AuthorsNoteMonth,
    RelaysMonth,
    RelaysHalf,
    #[serde(rename = "relays_90")]
    Relays90,
    OneRelayShare,
    RelaysP50,
    RelaysAnswered,
}

/// The period of a headline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grain {
    /// All time: the headline has no period.
    Whole,
    Day,
    Week,
    Month,
}

/// What a headline counts. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Events,
    Bytes,
    /// Pairs of an event and a relay on which it was seen.
    EventsOnRelays,
    Authors,
    Keys,
    Relays,
    /// 0 to 1.
    Share,
}

impl Headline {
    pub const ALL: [Headline; 20] = [
        Headline::EventsTotal,
        Headline::ReceivedBytesTotal,
        Headline::EventsOnRelaysTotal,
        Headline::AuthorsTotal,
        Headline::AuthorsOneEvent,
        Headline::OneTimeKeys,
        Headline::EventsDay,
        Headline::EventsMonth,
        Headline::AuthorsDay,
        Headline::AuthorsWeek,
        Headline::AuthorsMonth,
        Headline::AuthorsNewMonth,
        Headline::AuthorsTwoDaysMonth,
        Headline::AuthorsNoteMonth,
        Headline::RelaysMonth,
        Headline::RelaysHalf,
        Headline::Relays90,
        Headline::OneRelayShare,
        Headline::RelaysP50,
        Headline::RelaysAnswered,
    ];

    pub fn as_str(self) -> &'static str {
        self.is().0
    }

    pub fn grain(self) -> Grain {
        self.is().1
    }

    pub fn unit(self) -> Unit {
        self.is().2
    }

    /// Whether the value is of the relays that covered its period (docs/spec/statistics.md#coverage): not one of all time,
    /// and not the relays that answered, which the census counts.
    pub fn has_coverage(self) -> bool {
        self.grain() != Grain::Whole && self != Headline::RelaysAnswered
    }

    fn is(self) -> (&'static str, Grain, Unit) {
        match self {
            Headline::EventsTotal => ("events_total", Grain::Whole, Unit::Events),
            Headline::ReceivedBytesTotal => ("received_bytes_total", Grain::Whole, Unit::Bytes),
            Headline::EventsOnRelaysTotal => {
                ("events_on_relays_total", Grain::Whole, Unit::EventsOnRelays)
            }
            Headline::AuthorsTotal => ("authors_total", Grain::Whole, Unit::Authors),
            Headline::AuthorsOneEvent => ("authors_one_event", Grain::Whole, Unit::Authors),
            Headline::OneTimeKeys => ("one_time_keys", Grain::Whole, Unit::Keys),
            Headline::EventsDay => ("events_day", Grain::Day, Unit::Events),
            Headline::EventsMonth => ("events_month", Grain::Month, Unit::Events),
            Headline::AuthorsDay => ("authors_day", Grain::Day, Unit::Authors),
            Headline::AuthorsWeek => ("authors_week", Grain::Week, Unit::Authors),
            Headline::AuthorsMonth => ("authors_month", Grain::Month, Unit::Authors),
            Headline::AuthorsNewMonth => ("authors_new_month", Grain::Month, Unit::Authors),
            Headline::AuthorsTwoDaysMonth => {
                ("authors_two_days_month", Grain::Month, Unit::Authors)
            }
            Headline::AuthorsNoteMonth => ("authors_note_month", Grain::Month, Unit::Authors),
            Headline::RelaysMonth => ("relays_month", Grain::Month, Unit::Relays),
            Headline::RelaysHalf => ("relays_half", Grain::Month, Unit::Relays),
            Headline::Relays90 => ("relays_90", Grain::Month, Unit::Relays),
            Headline::OneRelayShare => ("one_relay_share", Grain::Month, Unit::Share),
            Headline::RelaysP50 => ("relays_p50", Grain::Month, Unit::Relays),
            Headline::RelaysAnswered => ("relays_answered", Grain::Day, Unit::Relays),
        }
    }
}

use crate::doc::page::costed;
format_word!(StatsSummaryFormat, "bigbrotr.stats.summary/1");
costed!(StatsSummaryDoc: page.cost);

/// The value of `meaning` of the summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SummaryMeaning {
    #[serde(
        rename = "The headline numbers as this installation showed them: for each period the first and the last value that its log holds, each with the insert day of its cut."
    )]
    Sentence,
}

/// A page of the headline numbers over time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsSummaryDoc {
    pub format: StatsSummaryFormat,
    pub meaning: SummaryMeaning,
    pub params: SummaryParams,
    pub range: AnswerRange,
    /// What moved behind the newest numbers, whatever the parameters: the newest first, `[]` when nothing passes.
    pub changes: Vec<Change>,
    /// The names of the log that are no headline of this build, whatever the parameters: a newer or an older build wrote
    /// them, and their numbers are not in `items`. `[]` for none.
    pub unknown_names: Vec<String>,
    /// One item per headline and period, by `name` in the order of the list of the headlines, then the oldest period
    /// first.
    pub items: Vec<SummaryItem>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// What was asked for, and the two thresholds of `changes`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryParams {
    /// Null: every headline.
    pub name: Option<Vec<Headline>>,
    /// A value that moved by this part of itself or more is `revised`.
    pub revised_share: f64,
    /// A share of covered relays that is lower than that of the month before by more than this is `coverage_fell`.
    pub coverage_fell_share: f64,
}

/// A value of a headline. A count is written as a whole number: `56204118`, not `56204118.0`.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Deserialize, JsonSchema)]
#[serde(transparent)]
#[schemars(inline)]
pub struct Number(pub f64);

impl Serialize for Number {
    // Below 2^53 each whole number is itself as `f64` and as `i64`.
    #[allow(clippy::as_conversions)]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const EXACT: f64 = 9_007_199_254_740_992.0;
        if self.0.fract() == 0.0 && self.0.abs() < EXACT {
            serializer.serialize_i64(self.0 as i64)
        } else {
            serializer.serialize_f64(self.0)
        }
    }
}

/// A value of the log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Shown {
    /// The value, in the unit of its headline.
    pub value: Number,
    /// The insert day of its cut, `YYYY-MM-DD`.
    pub as_of: String,
}

/// What kind of change it is. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Moved {
    /// An ended period whose value moved within 7 days.
    Revised,
    /// The covered relays of the last ended month are a smaller share than those of the month before.
    CoverageFell,
}

/// One thing that moved behind the newest numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Change {
    pub what: Moved,
    /// Null for `coverage_fell`, which is of every headline of the month.
    pub name: Option<Headline>,
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    /// The value 7 days before `last` or, for `coverage_fell`, the share of covered relays of the month before.
    pub before: Shown,
    pub last: Shown,
}

/// What the log says of one headline in one period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryItem {
    pub name: Headline,
    /// The first day of the period, `YYYY-MM-DD`. Null for a headline of all time, or after a removal the oldest month
    /// that a total of authors still covers.
    pub start: Option<String>,
    pub unit: Unit,
    /// The oldest value of the log.
    pub first: Shown,
    /// The newest one. The log writes a period while it is the last ended one or the one before, so a later change of the
    /// past is not in it.
    pub last: Shown,
    /// The `last` value of the period before; null when the log has none, and for a headline of all time.
    pub compared: Option<Compared>,
    /// The relative change from `compared` to `last`; null without one, and when it is 0.
    pub change: Option<f64>,
    /// True when either period has low coverage or their covered shares differ by more than 5 points: the change can be
    /// that of the collector. Null without `compared`, and for a value with no coverage.
    pub coverage_changed: Option<bool>,
    /// The coverage of the period at the cut of `last`; null for a value with no coverage.
    pub coverage: Option<ShownCoverage>,
    pub links: SummaryLinks,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Compared {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    pub value: Number,
}

/// The relays that covered the month in which a period starts, whatever the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShownCoverage {
    pub relays_covered: u64,
    pub relays_collected: u64,
    pub low_coverage: bool,
}

/// The request of the number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryLinks {
    /// The request whose one item holds the number as it is now; null for a headline that stands for no question.
    pub now: Option<String>,
}
