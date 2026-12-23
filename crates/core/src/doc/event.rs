//! `bigbrotr.event/1` (docs/spec/api.md#res-event) and `bigbrotr.event_relays/1` (docs/spec/api.md#res-event-relays):
//! one event with its presence summary, and each collected relay of it with its word, its sightings and its proof.

use std::num::NonZeroU64;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Missing, Presence, Provenance, WriteRelays};
use crate::{Access, Method};

format_word!(EventFormat, "bigbrotr.event/1");
format_word!(EventRelaysFormat, "bigbrotr.event_relays/1");

/// One event, its storage level, its presence summary and the author's write relays at its `created_at`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventDoc {
    pub format: EventFormat,
    pub event: EventBody,
    pub level: Stored,
    pub verified: Verified,
    /// The insert day of the first copy, `YYYY-MM-DD`.
    pub insert_day: String,
    pub provenance: Provenance,
    /// Null with provenance `off`.
    pub sightings: Option<SightingCounts>,
    /// Null with provenance `off`.
    pub presence: Option<EventPresence>,
    /// Null when no stored version of the author's kind 10002 held at `created_at`, when that version is stored at
    /// `meta`, and with provenance `off`.
    pub write_relays: Option<WriteRelays>,
    pub marks: Marks,
    /// The newest valid request of the author that sets `marks.deletion_requested`, by `created_at`, then the lowest
    /// id; null when there is none, and before v0.4.
    pub deletion_request: Option<EventRequest>,
    /// As `deletion_request`, for `marks.vanish_requested`.
    pub vanish_request: Option<EventRequest>,
    /// Every stored version of the event's coordinate (docs/spec/data.md#current-state), this one included, so never
    /// 0; null for a kind that is neither replaceable nor addressable.
    pub versions: Option<NonZeroU64>,
    /// Null when a count does not fit in the request budget, and before v0.4.
    pub references: Option<References>,
    pub missing: Missing,
    pub links: EventLinks,
}

/// An event by which the author asked for something: a kind 5 (NIP-09) or a kind 62 (NIP-62).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRequest {
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    pub created_at: u64,
}

/// The seven fields of NIP-01, hex in lower case; `lean` has `content` null, `meta` also `tags` and `sig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventBody {
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Option<Vec<Vec<String>>>,
    pub content: Option<String>,
    #[schemars(regex(pattern = "^[0-9a-f]{128}$"))]
    pub sig: Option<String>,
}

/// The storage level of the stored body (docs/spec/api.md#conventions); only a `full` event is a valid Nostr event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Stored {
    Full,
    Lean,
    Meta,
}

/// The id and the signature were verified at admission on the full event, at every level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Verified {
    pub id: bool,
    pub sig: bool,
    pub at: VerifiedAt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum VerifiedAt {
    Admission,
}

/// The sighting rows of the event by method (`bb.sightings_of`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SightingCounts {
    pub rows: u64,
    /// The first sighting of any method and source.
    pub first_seen_ms: i64,
    /// The first `live` sighting of this installation (`src = 0`); null when no relay sent it live.
    pub first_live_ms: Option<i64>,
    pub by_method: ByMethod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ByMethod {
    pub live: u64,
    pub req: u64,
    pub neg: u64,
    pub import: u64,
}

/// The presence summary at `at_ms` (`bb.presence_of`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventPresence {
    pub at_ms: i64,
    #[serde(flatten)]
    pub counts: Presence,
}

/// `replaced` comes from the direct current-state path from v0.3; the other marks need the `current` and
/// `deletion` tables and are null before v0.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Marks {
    /// A kind 5 by the same author targets it.
    pub deletion_requested: Option<bool>,
    /// A NIP-40 `expiration` in the past.
    pub expired: Option<bool>,
    /// A kind 62 of the author covers it.
    pub vanish_requested: Option<bool>,
    /// A newer version of a replaceable or addressable event exists.
    pub replaced: bool,
}

/// Exact counts of stored events that cite this event with an `e` tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct References {
    pub cited_by_notes: u64,
    pub reactions: u64,
    pub reposts: u64,
    pub zaps: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventLinks {
    pub relays: String,
}

/// A page of the collected relays of one event at `at_ms`, one item each: the relays with a sighting first, by
/// (`first_seen_ms`, `relay`), then the others by `relay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRelaysDoc {
    pub format: EventRelaysFormat,
    pub at_ms: i64,
    pub provenance: Provenance,
    /// Null with provenance `off`.
    pub presence: Option<Presence>,
    /// Empty with provenance `off`.
    pub items: Vec<EventRelay>,
    pub missing: Missing,
    pub next: Option<String>,
    pub plan: String,
    pub as_of_ms: i64,
}

/// One collected relay of the event. Every item has every key, whatever its word.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRelay {
    pub relay: String,
    pub presence: PresenceWord,
    /// Why the word is `unknown`; null for the other words.
    pub reason: Option<UnknownReason>,
    /// For `absent`: the end of the proving session, or the time of the removal; else null.
    pub absent_as_of_ms: Option<i64>,
    /// The first sighting of any method; null when there is none.
    pub first_seen_ms: Option<i64>,
    /// The sightings up to `at_ms`, one per method, access and import run, by `first_seen_ms`.
    pub sightings: Vec<RelaySighting>,
    /// The `gone` and `back` of later audits, by `at_ms`.
    pub transitions: Vec<Transition>,
    /// For `absent`; else null. The sightings before a removal are in `sightings`.
    pub proof: Option<Proof>,
}

/// The words of docs/spec/api.md#presence.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PresenceWord {
    Served,
    Announced,
    Absent,
    Unknown,
}

impl PresenceWord {
    pub fn as_str(self) -> &'static str {
        match self {
            PresenceWord::Served => "served",
            PresenceWord::Announced => "announced",
            PresenceWord::Absent => "absent",
            PresenceWord::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelaySighting {
    pub method: Method,
    pub access: Access,
    /// The import run that brought it; null for this installation.
    pub import_id: Option<u16>,
    pub first_seen_ms: i64,
    /// First seen minus `created_at`, only for a `live` sighting of this installation; else null.
    pub delay_ms: Option<i64>,
    /// The session of the relay and method that was open at `first_seen_ms`; null when none of this installation was.
    pub session: Option<u64>,
    /// The other URL of the relay by which the sighting came; absent when it came by the relay's own URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub alias: Option<String>,
}

/// The five reasons of docs/spec/api.md#presence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    NotAsked,
    Refused,
    NotProvable,
    RestrictedKind,
    Removed,
}

/// A `gone` or `back` of a later audit (docs/spec/collect.md#audit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Transition {
    pub change: TransitionState,
    pub at_ms: i64,
    pub session: u64,
    /// The removal cause of a `gone`, computed at read time; null for `back`.
    pub cause: Option<RemovalCause>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TransitionState {
    Gone,
    Back,
}

/// The removal causes of docs/spec/statistics.md#removal-causes, in the order of its rule: the first that holds is
/// the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemovalCause {
    Retention,
    Superseded,
    Deleted,
    Expired,
    Unexplained,
}

/// The proof of an `absent` (docs/spec/api.md#presence).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Proof {
    /// A closed session that covered the event's time and did not find it.
    Session(ProofSession),
    /// A `gone` row of a later audit, after the relay served the event (v0.5).
    Transition(Transition),
    /// A retention horizon of the relay below which the event's `created_at` falls (v0.5). A relay with no sighting is
    /// then `absent` but not `gone`.
    Retention(RetentionProof),
}

/// The session that proves absence at its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofSession {
    pub id: u64,
    pub method: Method,
    pub access: Access,
    pub t_from: u64,
    pub t_to: u64,
    pub status: crate::session::Status,
    pub ended_ms: i64,
}

/// The `retention` row of the relay whose `[t_from, t_min)` holds the event's `created_at`
/// (docs/spec/data.md#transitions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetentionProof {
    /// The end of the audit session that found the horizon: `absent_as_of_ms`.
    pub at_ms: i64,
    pub session: u64,
    pub access: Access,
    /// The start of the audited window.
    pub t_from: u64,
    /// The oldest `created_at` that the relay holds in the window.
    pub t_min: u64,
    pub cause: RetentionCause,
}

/// The removal cause of a retention proof: always `retention`, the first cause of
/// docs/spec/statistics.md#removal-causes, so no other word reads as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionCause {
    Retention,
}
