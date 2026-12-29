//! `bigbrotr.events/1` (docs/spec/api.md#res-events): a page of the events that match a filter, newest first or by
//! arrival.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{EventBody, KindRange, Marks, Missing, Page, Stored, present};
use crate::Method;

use super::page::costed;
format_word!(EventsFormat, "bigbrotr.events/1");
costed!(EventsDoc: page.cost);

/// A page of events. It can have fewer items than `limit`, also none, where the request budget or the most bytes of a
/// page ended the walk early: only a null `next` is the end. When every kind of the filter is stored at `skip`, `items`
/// and `next` are null and `missing` is `{"items": "not_collected"}`: an empty list would read as "none exist". So are
/// they with `not_measured` when nothing is found and `untagged_kinds` names a kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventsDoc {
    pub format: EventsFormat,
    pub items: Option<Vec<EventItem>>,
    // docs/spec/api.md#search.
    /// A search matches at most this many events in the whole range of its filter: a row that a merge has not replaced yet
    /// counts too. Absent without `search`, and where the count costs more than the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub matching_at_most: Option<u64>,
    // docs/spec/api.md#search.
    /// Unix seconds: the search read only the events with a `created_at` from this time on, and `matching_at_most` counts
    /// these alone, because the index of the older months is not built yet. Absent when it read the whole range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub searched_from: Option<u64>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip`; `[]` when none, and for a filter with no
    /// `kinds`.
    pub skipped_kinds: Vec<u16>,
    // docs/spec/statistics.md#untagged.
    /// The kinds of which a stored event can have lost a tag that the filter asks for, as at `meta`: the walk does not
    /// have it. Those of the filter, each a number; of every kind, as numbers and ranges, for a filter with no `kinds`.
    /// `[]` when none.
    pub untagged_kinds: Vec<KindRange>,
    // docs/spec/security.md#public-mode.
    /// The restricted kinds that the filter can match and that the answer leaves out, stored or not, because the request
    /// has no token; `[]` with one.
    pub restricted_kinds: Vec<u16>,
    /// The asked ids (hex), then the asked coordinates (`kind:pubkey:d`), with no stored event, in the order of the
    /// request; absent when the filter has neither, or when nothing was read because every kind is skipped. To a request
    /// without a token an id of an event of `restricted_kinds` is one of these, as an id that nothing has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub not_found: Option<Vec<String>>,
    /// The asked coordinates of a restricted kind, stored or not, which a request without a token does not get; present
    /// when `not_found` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub restricted: Option<Vec<String>>,
    pub missing: Missing,
    /// The insert day (`YYYY-MM-DD`) up to which the requests of the authors are in the marks of the items: a `false` says
    /// nothing of a request that arrived later, and an item that arrived later has null (`not_yet`). Null before the
    /// first closed day, and with no item.
    pub marks_to: Option<String>,
    // docs/spec/api.md#newest.
    /// Unix seconds: the list has no event with a later `created_at`. The `until` of the filter, or with none 15 minutes
    /// after the request for the first page. Null: the list has no such end.
    pub until: Option<u64>,
    /// Unix seconds: every event of the filter with a later `created_at` is on this page or on one before it. Null when
    /// `next` is, and on a page by arrival.
    pub read_to: Option<u64>,
    /// Only on a page by `created_at` with no item and a `next`: the budget of the request ended before the walk met an
    /// event, so the list is not complete. What to change to get there in fewer requests, in the words of a
    /// `422 query-too-broad`; or go on with `next`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub fix: Option<Vec<String>>,
    /// Only on a page by arrival with a `next`: the milliseconds from `next` to the newest acknowledged epoch. 0: the
    /// walk has all that is stored now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub behind_ms: Option<u64>,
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
    // docs/spec/api.md#arrival.
    /// The time `w` of the epoch of its `by_arrival` row; only on a page by arrival, absent on a page by `created_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "i64")]
    pub arrived_ms: Option<i64>,
    /// With `with=relays` alone: the sightings of the event, one per relay and method, by `first_seen_ms`. Null where
    /// provenance was off when the event arrived (`not_recorded`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<Vec<SeenOn>>")]
    pub relays: Option<Option<Vec<SeenOn>>>,
}

/// The first sighting of an event by one relay and method, of any access and import run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeenOn {
    /// The canonical URL.
    pub relay: String,
    pub method: Method,
    /// The time of the first sighting of the event there by this method, in Unix milliseconds.
    pub first_seen_ms: i64,
}
