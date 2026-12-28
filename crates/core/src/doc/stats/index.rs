//! `bigbrotr.stats/1`: every statistics question of the build, with its answer now (docs/spec/api.md#res-stats-index). It
//! is printed from the one list of the questions.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Period;
use super::headline::{Number, Unit};
use super::meaning::{Counted, Param, Theme, Value};
use crate::doc::{FirstCount, Missing};

format_word!(StatsIndexFormat, "bigbrotr.stats/1");

/// The list of the statistics questions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsIndexDoc {
    pub format: StatsIndexFormat,
    pub items: Vec<IndexItem>,
    /// The questions that this installation cannot answer, each by its `question` with its word; and `<question>.now` of
    /// an answered one whose number the log of the headlines does not have yet.
    pub missing: Missing,
    /// Null once a day is counted.
    pub first_count: Option<FirstCount>,
    pub links: IndexOfStatsLinks,
}

/// One question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IndexItem {
    /// The word of the command `bigbrotr stats <question>`.
    pub question: String,
    /// The group of the question on a page.
    pub theme: Theme,
    /// The question in words: `How many events were published?`.
    pub asks: String,
    /// The `meaning` of its document: what is counted, on which axis and among what.
    pub meaning: String,
    /// Which events its counts take.
    pub counts: Counted,
    pub axis: Axis,
    /// The periods of its items; `[]` for a question about the last days.
    pub periods: Vec<Period>,
    /// The parameters of this question; `as_of`, `limit` and `cursor` go with every one, and `since`, `until` and `month`
    /// with each one that has periods.
    pub params: Vec<IndexParam>,
    /// What its counts are read against; null for a question that counts what was seen.
    pub denominator: Option<String>,
    pub as_of: KeptState,
    /// The SQL views of the same numbers.
    pub views: Vec<String>,
    /// False when the question, asked with no parameter, has no list of items here: `missing` has the word.
    pub available: bool,
    /// The last insert day that the tables of the question hold, `YYYY-MM-DD`; null before the first one.
    pub complete_to: Option<String>,
    /// The insert day that brings the first rows, `YYYY-MM-DD`, where they wait for more than the next count:
    /// `first_day` of the arrival spread in the first week of an installation. Null for every other question, before the
    /// first count, and from that day on.
    pub first_day: Option<String>,
    /// The number that stands for the question in its last ended period; null for a question with none, for one whose last
    /// two ended periods hold no event, and with its word in `missing` before the first number is shown.
    pub now: Option<Now>,
    pub links: QuestionLinks,
}

/// The time that the items of a question are of. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// The `created_at` of the events.
    CreatedAt,
    /// The time at which this installation asked a relay for an id.
    AskedAt,
    /// The ended UTC days of the census.
    CensusDay,
    /// The day on which this installation wrote the event; the answer is of one day, that of `as_of`.
    InsertDay,
}

/// Whether an answer at an earlier insert day can be asked. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeptState {
    /// An earlier `as_of` is exact.
    PerInsertDay,
    /// The tables keep only their last state: an `as_of` is refused.
    LastState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IndexParam {
    /// The name of the parameter; the flag of the command has hyphens in place of `_`.
    pub name: String,
    /// Null: with none given the answer is of everything.
    pub default: Option<ParamValue>,
    /// The words that it takes; null for a parameter with other values.
    pub values: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ParamValue {
    Count(u64),
    Share(f64),
    Word(String),
}

impl From<&Param> for IndexParam {
    fn from(param: &Param) -> IndexParam {
        let owned = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
        IndexParam {
            name: param.name.to_owned(),
            default: param.default.map(|value| match value {
                Value::Word(word) => ParamValue::Word(word.to_owned()),
                Value::Count(count) => ParamValue::Count(count),
                Value::Share(share) => ParamValue::Share(share),
            }),
            values: param.values.map(owned),
        }
    }
}

/// The newest period of the headline of a question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Now {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    /// The field that holds the value in the one item of `links.now`.
    pub field: String,
    pub value: Number,
    pub unit: Unit,
    /// The relative change on the period before; null when there is none.
    pub change: Option<f64>,
    /// As in the summary: the change can be that of the collector.
    pub coverage_changed: Option<bool>,
    /// The insert day at which the value was shown, `YYYY-MM-DD`.
    pub as_of: String,
    /// The values of the newest ended periods that the log holds, 13 at most, the oldest first; null for a period between
    /// two of them that it does not hold.
    pub series: Vec<Option<Number>>,
    /// Null for a value with no coverage.
    pub low_coverage: Option<bool>,
}

/// The requests of the question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionLinks {
    /// The question with no parameter; null for `relay`, which is about one relay.
    #[serde(rename = "self")]
    pub self_: Option<String>,
    /// The request whose one item holds the value of `now`; null when `now` is.
    pub now: Option<String>,
    /// How the question is counted.
    pub methods: String,
}

/// Where to read on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexOfStatsLinks {
    /// The path of this list.
    #[serde(rename = "self")]
    pub self_: String,
    /// The headline numbers over time.
    pub summary: String,
}

impl Default for IndexOfStatsLinks {
    fn default() -> IndexOfStatsLinks {
        IndexOfStatsLinks {
            self_: "/v1/stats".to_owned(),
            summary: "/v1/stats/summary".to_owned(),
        }
    }
}
