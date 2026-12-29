//! `bigbrotr.event/1` (docs/spec/api.md#res-event) and `bigbrotr.event_relays/1` (docs/spec/api.md#res-event-relays):
//! one event with its presence summary, and each collected relay of it with its word, its sightings and its proof.

use std::num::NonZeroU64;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Cost, Links, Missing, Presence, Provenance, WriteRelays, thousands};
use crate::nip19::short;
use crate::time::at_second;
use crate::{Access, Method};

use super::page::costed;
format_word!(EventFormat, "bigbrotr.event/1");
format_word!(EventRelaysFormat, "bigbrotr.event_relays/1");
costed!(EventRelaysDoc: cost);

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
    /// Null with provenance `off`, and in the answer of a scan.
    pub sightings: Option<SightingCounts>,
    /// Null with provenance `off`, and in the answer of a scan.
    pub presence: Option<EventPresence>,
    /// Null when no stored version of the author's kind 10002 held at `created_at`, when that version is stored at
    /// `meta`, with provenance `off`, and in the answer of a scan.
    pub write_relays: Option<WriteRelays>,
    pub marks: Marks,
    /// The requests that arrived up to here are in `marks`: a `false` says nothing of a later one. Null before the first
    /// epoch of collect.
    #[schemars(title = "Marks as of")]
    pub marks_as_of_ms: Option<i64>,
    /// The newest valid request of the author that sets `marks.deletion_requested`, by `created_at`, then the lowest
    /// id; null when there is none.
    pub deletion_request: Option<EventRequest>,
    /// As `deletion_request`, for `marks.vanish_requested`.
    pub vanish_request: Option<EventRequest>,
    // docs/spec/data.md#current-state.
    /// Every stored version of the event's coordinate, this one included, so never 0; null for a kind that is neither
    /// replaceable nor addressable.
    pub versions: Option<NonZeroU64>,
    /// What cites the event; null when a count does not fit in the budget of the request.
    pub references: Option<References>,
    pub missing: Missing,
    pub links: EventLinks,
}

impl EventDoc {
    /// What the marks say, the same by every door, one sentence each: `its author asked for its deletion 2026-12-24
    /// 06:36:53 UTC, request 867a18da…fefc; 6 relays served it, and no removal is known`. With no mark, up to when that
    /// holds.
    pub fn asked(&self) -> Vec<String> {
        let mut said = Vec::new();
        let marks = &self.marks;
        let mut unknown = Vec::new();
        for (what, mark, request, field) in [
            (
                "for its deletion",
                marks.deletion_requested,
                &self.deletion_request,
                "marks.deletion_requested",
            ),
            (
                "every relay to delete all events of this key",
                marks.vanish_requested,
                &self.vanish_request,
                "marks.vanish_requested",
            ),
        ] {
            let by = match request {
                Some(EventRequest { id, created_at }) => {
                    format!(" {}, request {}", at(*created_at), short(id))
                }
                None => String::new(),
            };
            let word = self.missing.0.iter().find(|(path, _)| path == field);
            match (mark, word) {
                (Some(true), _) => said.push(format!("its author asked {what}{by}")),
                (None, Some((_, word))) => {
                    unknown.push(format!("whether its author asked {what}: {}", word.label()));
                }
                _ => {}
            }
        }
        // `served` counts a relay from its first copy on: it is no answer that came after the request, and the presence
        // of an instant before the request says nothing of what followed
        let request = self.deletion_request.as_ref();
        let request = request.or(self.vanish_request.as_ref());
        let follows = |at_ms: i64| {
            request.is_none_or(|r| u64::try_from(at_ms / 1_000).is_ok_and(|at| at >= r.created_at))
        };
        let presence = self.presence.as_ref().filter(|p| follows(p.at_ms));
        if let (Some(first), Some(p)) = (said.first_mut(), presence) {
            let served = match p.counts.served {
                0 => "no relay is known to have it".to_owned(),
                1 => "1 relay served it, and no removal is known".to_owned(),
                n => format!("{} relays served it, and no removal is known", thousands(n)),
            };
            *first = format!("{first}; {served}");
        }
        if marks.expired == Some(true) {
            said.push("its own expiration time has passed".to_owned());
        }
        if said.is_empty() && unknown.is_empty() {
            let to = self.marks_as_of_ms.map(at_second);
            let to = to.map_or(String::new(), |to| format!(" up to {to}"));
            said.push(format!("no stored request of its author to delete it{to}"));
        }
        said.append(&mut unknown);
        said
    }
}

fn at(created_at: u64) -> String {
    // a later one has no year of four digits
    let ms = i64::try_from(created_at)
        .ok()
        .filter(|s| *s < 253_402_300_800);
    let ms = ms.map(|s| s * 1_000);
    ms.map_or_else(|| created_at.to_string(), at_second)
}

/// An event by which the author asked for something: a kind 5 (NIP-09) or a kind 62 (NIP-62).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRequest {
    /// The id of the request event, lower-case hex.
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    pub created_at: u64,
}

/// The seven fields of NIP-01, hex in lower case; `lean` has `content` null, `meta` also `tags` and `sig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventBody {
    /// The event id, lower-case hex.
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    /// The public key of the author, lower-case hex.
    #[schemars(title = "Author")]
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub pubkey: String,
    pub created_at: u64,
    /// The kind number.
    pub kind: u16,
    /// The tags of the event as signed; null at the level `meta`.
    pub tags: Option<Vec<Vec<String>>>,
    /// The content of the event as signed; null at a level that does not keep it.
    pub content: Option<String>,
    /// The signature, lower-case hex; null at the level `meta`.
    #[schemars(title = "Signature")]
    #[schemars(regex(pattern = "^[0-9a-f]{128}$"))]
    pub sig: Option<String>,
}

// docs/spec/api.md#conventions.
/// The storage level of the stored body; only a `full` event is a valid Nostr event. A closed list.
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
    /// The id is the hash of the event.
    pub id: bool,
    /// The signature is one of the author for that id.
    #[schemars(title = "Signature")]
    pub sig: bool,
    /// When the two were checked.
    pub at: VerifiedAt,
}

/// When the id and the signature were checked. A closed list.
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
    /// The sightings by the way that they came.
    #[schemars(title = "By method")]
    pub by_method: ByMethod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ByMethod {
    /// The sightings from a live subscription.
    pub live: u64,
    /// The sightings from a request for stored events.
    pub req: u64,
    /// The sightings from a NIP-77 listing: the relay announced the id.
    pub neg: u64,
    /// The sightings that came with an import.
    pub import: u64,
}

/// The presence summary at `at_ms` (`bb.presence_of`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventPresence {
    /// The instant that the answer is about, in Unix milliseconds.
    #[schemars(title = "At")]
    pub at_ms: i64,
    #[serde(flatten)]
    pub counts: Presence,
}

/// What a later event or the time changed for this one. A mark is null while its table is not built.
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
    /// The notes that cite the event.
    pub cited_by_notes: u64,
    /// The reactions to the event.
    pub reactions: u64,
    /// The reposts of the event.
    pub reposts: u64,
    /// The zap receipts for the event; no one of them is verified.
    pub zaps: u64,
}

/// The paths of the documents beside this one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventLinks {
    /// The path of this document; with `at` when an instant was asked for.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: String,
    /// The path of the list of the relays of this event.
    pub relays: String,
}

/// A page of the relays of one event at `at_ms`, one item each: the relays with a sighting first, by
/// (`first_seen_ms`, `relay`), then the others by `relay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRelaysDoc {
    pub format: EventRelaysFormat,
    /// The instant that the answer is about, in Unix milliseconds.
    #[schemars(title = "At")]
    pub at_ms: i64,
    pub provenance: Provenance,
    /// Null with provenance `off`.
    pub presence: Option<Presence>,
    /// Empty with provenance `off`.
    pub items: Vec<EventRelay>,
    pub missing: Missing,
    pub next: Option<String>,
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

/// One collected relay of the event. Every item has every key, whatever its word.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventRelay {
    pub relay: String,
    pub presence: PresenceWord,
    /// Why the word is `unknown`; null for the other words.
    pub reason: Option<UnknownReason>,
    /// For `absent`: the start of the proving session, or the time of the removal; else null.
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

// docs/spec/api.md#presence.
/// Whether the relay has the event: `served` it, `announced` its id, is proven not to have it (`absent`), or nothing
/// tells (`unknown`). A closed list.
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
    pub const ALL: [PresenceWord; 4] = [
        PresenceWord::Served,
        PresenceWord::Announced,
        PresenceWord::Absent,
        PresenceWord::Unknown,
    ];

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
    /// The first time that the relay sent or announced the event, in Unix milliseconds.
    #[schemars(title = "First seen")]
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

// docs/spec/api.md#presence.
/// Why the presence is `unknown`. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    NotAsked,
    Refused,
    NotProvable,
    RestrictedKind,
    Removed,
}

// docs/spec/collect.md#audit.
/// A `gone` or `back` of a later audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Transition {
    /// What the audit found: the event `gone` from the relay, or `back` on it.
    pub change: TransitionState,
    /// The start of the audit session that saw it, in Unix milliseconds: the relay said what it holds at that time or
    /// later.
    pub at_ms: i64,
    /// The end of that session: the relay said it by then.
    pub ended_ms: i64,
    /// The number of the audit session.
    pub session: u64,
    /// The removal cause of a `gone`, computed at read time; null for `back`.
    pub cause: Option<RemovalCause>,
    /// For `back`, how the session read the relay: `req` got the event from its pages; `neg` compared sets of ids, and got
    /// the id alone, or a target of a deletion request by its id. Null for `gone`.
    #[serde(default)]
    pub method: Option<Method>,
}

/// What an audit found: the event left the relay, or it is there again. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TransitionState {
    Gone,
    Back,
}

// docs/spec/statistics.md#removal-causes.
/// Why a relay dropped an event: the first cause of the list that holds. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemovalCause {
    Retention,
    Superseded,
    Deleted,
    Expired,
    Unexplained,
}

// docs/spec/api.md#presence.
/// The proof of an `absent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Proof {
    /// A closed session that covered the event's time and did not find it.
    Session(ProofSession),
    /// A `gone` row of a later audit, after the relay served the event.
    Transition(Transition),
    /// A retention horizon of the relay below which the event's `created_at` falls. A relay with no sighting is then
    /// `absent` but not `gone`.
    Retention(RetentionProof),
}

/// The session that proves absence as of its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofSession {
    /// The number of the session.
    pub id: u64,
    pub method: Method,
    pub access: Access,
    pub t_from: u64,
    pub t_to: u64,
    pub status: crate::session::Status,
    pub ended_ms: i64,
}

// docs/spec/data.md#transitions.
/// The `retention` row of the relay whose `[t_from, t_min)` holds the event's `created_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetentionProof {
    /// The start of the audit session that found the horizon: `absent_as_of_ms`.
    pub at_ms: i64,
    /// The end of that session.
    pub ended_ms: i64,
    /// The number of the audit session that found the horizon.
    pub session: u64,
    pub access: Access,
    /// The start of the audited window.
    pub t_from: u64,
    /// The oldest `created_at` that the relay holds in the window, of the kind `kind` when it has one.
    pub t_min: u64,
    /// The kind of the event, when the relay drops this kind sooner than the rest: it holds older events of other kinds.
    /// Null: the horizon of the whole relay.
    pub kind: Option<u16>,
    pub cause: RetentionCause,
}

// docs/spec/statistics.md#removal-causes.
/// The removal cause of a retention proof, always `retention`. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionCause {
    Retention,
}
