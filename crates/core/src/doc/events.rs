//! `bigbrotr.events/1` (docs/spec/api.md#res-events): a page of the events that match a filter, newest first or by
//! arrival.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{EventBody, Marks, Missing, Page, Stored};

format_word!(EventsFormat, "bigbrotr.events/1");

/// A page of events. It can have fewer items than `limit`, also none, where the request budget ended the walk early:
/// only a null `next` is the end. When every kind of the filter is stored at `skip`, `items` and `next` are null and `missing`
/// is `{"items": "not_collected"}`: an empty list would read as "none exist".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventsDoc {
    pub format: EventsFormat,
    pub items: Option<Vec<EventItem>>,
    /// The events that match a search, on every page; absent without `search` (docs/spec/api.md#search).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub matching: Option<u64>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip`; `[]` when none, and for a filter with no
    /// `kinds`.
    pub skipped_kinds: Vec<u16>,
    /// The asked ids (hex), then the asked coordinates (`kind:pubkey:d`), with no stored event, in the order of the
    /// request; absent when the filter has neither, or when nothing was read because every kind is skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub not_found: Option<Vec<String>>,
    pub missing: Missing,
    /// Unix seconds: every event of the filter with a later `created_at` is on this page or on one before it. Null when
    /// `next` is, on a page by arrival and on a page of a search.
    pub read_to: Option<u64>,
    #[serde(flatten)]
    pub page: Page,
}

/// One event of the page with its storage level and the four marks of the event document; a marked event stays in
/// the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventItem {
    /// The signed event alone, as in `bigbrotr.event/1`: a verifier takes it as it is.
    pub event: EventBody,
    pub level: Stored,
    pub marks: Marks,
    /// The time `w` of the epoch of its `by_arrival` row; only on a page by arrival, absent on a page by
    /// `created_at` (docs/spec/api.md#arrival).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "i64")]
    pub arrived_ms: Option<i64>,
    /// Why the event is at its place in a search; absent without `search`.
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Match")]
    pub matched: Option<Match>,
}

/// How an event matches a search (docs/spec/api.md#search).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Match {
    /// The whole query is in the event as one phrase.
    pub phrase: bool,
    /// The distinct terms of the query that the event holds, all of them.
    pub terms: u32,
}
