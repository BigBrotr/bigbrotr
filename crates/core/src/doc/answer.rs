//! `bigbrotr.answer/1`: the answer to a question of `core::questions`, in one form for all of them.

use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::CountOfAll;
use crate::questions::QUESTIONS;

format_word!(AnswerFormat, "bigbrotr.answer/1");

/// A page of the rows that answer a question. `question`, `as_of`, `relay_map` and `rule` name the numbers: with the same four
/// a number is always the same.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Answer {
    pub format: AnswerFormat,
    /// The word of the question, as in its path and its command.
    pub question: String,
    /// The numbers are those at the end of this UTC day, `YYYY-MM-DD`; null before the first count.
    pub as_of: Option<String>,
    /// The map by which two addresses are one relay; null before the first count and while there is none.
    pub relay_map: Option<RelayMap>,
    /// What counts, as 8 hex digits: another number when a text of the count is another one. Null before the first count.
    pub rule: Option<String>,
    /// The first and the last month of the answer, `YYYY-MM`.
    pub since: String,
    /// The last month of the answer.
    pub until: String,
    /// The kinds that were asked for; `[]`: every kind.
    pub kinds: Vec<u16>,
    /// The rows of this page, in the form of the question.
    #[schemars(schema_with = "rows")]
    pub rows: Vec<Box<RawValue>>,
    /// Why there is no row; null with one, and for a page after the last one.
    pub why_none: Option<WhyNone>,
    /// The months of the answer in which this installation did not write down which relay had an event. They have no row.
    pub months_not_recorded: Vec<String>,
    /// The months of the answer that were removed from the record. Their numbers are those of before, by the relay map of that
    /// time.
    pub months_removed: Vec<String>,
    /// All is counted again now, and so far of it is done; these numbers stand until its end. Null when nothing is.
    pub counting: Option<CountOfAll>,
    /// The line to cite these numbers by, with the command that gives them again; null before the first count.
    pub cite: Option<String>,
    /// The `cursor` of the next page; null after the last one.
    pub next: Option<String>,
}

/// The map of the addresses that are one relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayMap {
    /// Its number, which grows by 1 with each change.
    pub version: u32,
    /// The UTC day on which it was made, `YYYY-MM-DD`.
    pub of: String,
}

/// Why an answer has no row. An open list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum WhyNone {
    /// No event can be counted yet.
    NotCountedYet {
        /// The UTC day whose end brings the first numbers, `YYYY-MM-DD`; null when this installation never listened to a
        /// relay.
        first_day: Option<String>,
    },
    /// This installation does not collect these kinds, or does not listen to relays at all.
    NotCollected,
    /// In a month of the answer it did not write down which relay had an event, so nobody knows.
    NotRecorded,
    /// It looked, and there is no such event.
    NothingFound,
}

impl fmt::Display for WhyNone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WhyNone::NotCountedYet {
                first_day: Some(day),
            } => write!(f, "not counted yet: the first numbers come after the end of {day} (UTC)"),
            WhyNone::NotCountedYet { first_day: None } => {
                f.write_str("not counted yet: the first count runs")
            }
            WhyNone::NotCollected => f.write_str("not collected by this installation"),
            WhyNone::NotRecorded => f.write_str(
                "not known: this installation did not write down which relays had the events",
            ),
            WhyNone::NothingFound => f.write_str("no such event"),
        }
    }
}

fn rows(generator: &mut SchemaGenerator) -> Schema {
    let of_each: Vec<Schema> = (QUESTIONS.iter())
        .map(|question| (question.rows.schema)(generator))
        .collect();
    json_schema!({ "type": "array", "items": { "anyOf": of_each } })
}
