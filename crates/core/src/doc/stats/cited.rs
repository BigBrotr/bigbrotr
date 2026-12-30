//! `bigbrotr.stats.cited/1`: the events that the most different authors referred to on one insert day (`cited_day`,
//! docs/spec/statistics.md#cited-day).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::CitedMeaning;
use crate::doc::{AuthorRankRun, Citation, Complete, EventBody, Marks, Missing, StatsPage, Stored};

use crate::doc::page::costed;
format_word!(CitedFormat, "bigbrotr.stats.cited/1");
costed!(CitedDoc: page.cost);

/// A page of the most cited events of the insert day `cut.as_of`, the one with the most different authors first, then by
/// id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CitedDoc {
    pub format: CitedFormat,
    pub meaning: CitedMeaning,
    pub params: CitedParams,
    /// The ranking that `ranked` is of: the newest run when the day was counted. Null when `ranked` is.
    pub ranking: Option<AuthorRankRun>,
    /// Null when every kind of the reference is stored at `skip` (`not_collected`) or some at `meta` and the others so
    /// (`not_measured`).
    pub items: Option<Vec<CitedEvent>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// Which references the answer counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CitedParams {
    pub reference: Reference,
    /// Absent for the events that are not in this record too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Only")]
    pub only: Option<Only>,
}

/// Which of the cited events the answer has. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Only {
    /// Those that are in this record.
    Stored,
}

impl Only {
    pub fn word(self) -> &'static str {
        match self {
            Only::Stored => "stored",
        }
    }
}

/// How an event refers to another one. An open list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Reference {
    /// Each of the others; an author counts once.
    #[default]
    Any,
    /// Kinds 1 and 1111: the parent.
    Reply,
    /// Kinds 1 and 1111: a `q` tag.
    Quote,
    /// Kind 7.
    Reaction,
    /// Kinds 6 and 16.
    Repost,
    /// Kind 9735: the author is the service that signed the receipt.
    Zap,
}

impl Reference {
    pub fn word(self) -> &'static str {
        match self {
            Reference::Any => "any",
            Reference::Reply => "reply",
            Reference::Quote => "quote",
            Reference::Reaction => "reaction",
            Reference::Repost => "repost",
            Reference::Zap => "zap",
        }
    }

    /// The kinds of the events that refer so.
    pub fn kinds(self) -> &'static [u16] {
        match self {
            Reference::Any => &[1, 6, 7, 16, 1111, 9735],
            Reference::Reply | Reference::Quote => &[1, 1111],
            Reference::Reaction => &[7],
            Reference::Repost => &[6, 16],
            Reference::Zap => &[9735],
        }
    }
}

/// An event with the different authors who referred to it on the day. The author of the event never counts, and an author
/// counts once in each number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CitedEvent {
    /// The id of the event that the others refer to.
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    /// Those of the reference of `params`: they give the event its place.
    pub authors: u64,
    /// Of these, the keys that the ranking puts closer to its seeds than a key picked at random: a score above 1 / `nodes`.
    /// Null when the day was counted with no ranking, or `[rank] seeds` is empty.
    pub ranked: Option<u64>,
    /// Those who replied to it. Null, as the next four, when the kinds of the reference are stored at `skip` or `meta`.
    pub replies: Option<u64>,
    /// Those who quoted it.
    pub quotes: Option<u64>,
    /// Those who reacted to it.
    pub reactions: Option<u64>,
    /// Those who reposted it.
    pub reposts: Option<u64>,
    /// The services that signed a zap receipt for it.
    pub zaps: Option<u64>,
    /// Whether this record holds the event. Null, with `over_budget` for `items.event` in `missing`, when the time of the
    /// request ended before it was looked up.
    pub stored: Option<bool>,
    /// The signed event, as in `bigbrotr.events/1`; null, as `level` and `marks`, when `stored` is not true.
    pub event: Option<EventBody>,
    pub level: Option<Stored>,
    pub marks: Option<Marks>,
}
