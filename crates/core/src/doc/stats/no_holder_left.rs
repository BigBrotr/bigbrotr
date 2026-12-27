//! `bigbrotr.stats.no_holder_left/1`: the events that no audited holder still has, per month and kind
//! (`no_holder_left`, docs/spec/statistics.md#no-holder-left). It does not say that an event is gone from Nostr:
//! relays outside this installation may hold it.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AnalyticsError, Items, MISSES_NONE, MonthRow, NoHolderLeftMeaning, NoParams, NotRecorded,
    PageItem, sum,
};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

format_word!(NoHolderLeftFormat, "bigbrotr.stats.no_holder_left/1");
costed!(NoHolderLeftDoc: page.cost);

/// A page of the events per month and kind whose copy no audited holder still has, beside those with a holder never
/// audited and those gone for a stated cause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoHolderLeftDoc {
    pub format: NoHolderLeftFormat,
    pub meaning: NoHolderLeftMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    /// The oldest month first, then by kind. Null with its word in `missing` when none is known.
    pub items: Option<Items<NoHolderLeftItem>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// One item: the events of a month and kind, or a month that is not recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NoHolderLeftItem {
    Counted(NoHolderLeft),
    NotRecorded(NotRecorded<NoHolderLeft>),
}

/// The events of one month and kind, as given; `NoHolderLeft::try_from` checks that the three sets fit in `events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoHolderLeftFields {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    pub kind: u16,
    /// The events with at least one holder.
    pub events: u64,
    /// On every holder, audited, the copy is gone with the cause `unexplained`.
    pub none_left: u64,
    /// A holder's copy is gone for a stated cause: out of the set.
    pub caused: u64,
    /// A holder had no `ok` audit after its first sighting there: unknown.
    pub not_audited: u64,
    /// Empty: each column has its number.
    pub missing: Missing,
}

/// The events of one month and kind: `none_left`, `caused` and `not_audited` are apart, so their sum is at most
/// `events`; the rest is still held by an audited holder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "NoHolderLeftFields", into = "NoHolderLeftFields")]
pub struct NoHolderLeft(NoHolderLeftFields);

impl Deref for NoHolderLeft {
    type Target = NoHolderLeftFields;

    fn deref(&self) -> &NoHolderLeftFields {
        &self.0
    }
}

impl From<NoHolderLeft> for NoHolderLeftFields {
    fn from(n: NoHolderLeft) -> NoHolderLeftFields {
        n.0
    }
}

impl TryFrom<NoHolderLeftFields> for NoHolderLeft {
    type Error = AnalyticsError;

    fn try_from(f: NoHolderLeftFields) -> Result<NoHolderLeft, AnalyticsError> {
        let rule = if sum(&[f.none_left, f.caused, f.not_audited]).is_none_or(|s| s > f.events) {
            Some("none_left + caused + not_audited is at most events")
        } else {
            (!f.missing.0.is_empty()).then_some(MISSES_NONE)
        };
        match rule {
            Some(rule) => Err(AnalyticsError {
                row: format!("{} kind {}", f.month, f.kind),
                rule,
            }),
            None => Ok(NoHolderLeft(f)),
        }
    }
}

impl PageItem for NoHolderLeftItem {
    type Key = u16;

    fn key(&self) -> (&str, Option<u16>) {
        match self {
            NoHolderLeftItem::Counted(r) => (&r.month, Some(r.kind)),
            NoHolderLeftItem::NotRecorded(m) => (&m.month, None),
        }
    }
}

impl MonthRow for NoHolderLeft {
    const NAME: &'static str = "NoHolderLeft";
    const COLUMNS: &'static [&'static str] = &[
        "as_of",
        "kind",
        "events",
        "none_left",
        "caused",
        "not_audited",
    ];
}
