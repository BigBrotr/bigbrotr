//! `bigbrotr.author/1` (docs/spec/api.md#res-author): one author's profile, counts, declared relays with the outbox
//! check, the relays where its events are found, its rank and the measured counts beside it. The rank, the counts and
//! the follows gained and lost have their source from v0.10 and are `null` before it.

use std::fmt;
use std::num::NonZeroU64;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Links, Missing, RelaysBucket, Stored};

format_word!(AuthorFormat, "bigbrotr.author/1");

/// The outbox check counts the newest events of the author in its 90 days, this many (start value).
pub const CHECKED_EVENTS: u16 = 10_000;

/// One author: profile, counts per kind, follows, declared relays with the outbox check, where its events are
/// found, events per month, its rank and the counts beside it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorDoc {
    pub format: AuthorFormat,
    /// Hex, lower case.
    pub pubkey: String,
    /// The current kind 0; null when no kind 0 is stored.
    pub profile: Option<Profile>,
    /// The published events up to `complete_to` (`author_kind`), also those that were replaced, deleted or expired
    /// since; null when each stored event of the key came after it.
    pub events: Option<AuthorEvents>,
    /// How many of the same events carry each mark now. An event can carry several, and none is taken off `events`. Null
    /// with `events`, and alone when the events do not fit the budget of the request (`over_budget`).
    pub marked: Option<AuthorMarked>,
    /// The same events per kind, the most first; null with `events`.
    pub kinds: Option<Vec<KindEvents>>,
    /// The follow count of the current kind 3; null when no kind 3 is stored at `full` or `lean`.
    pub follows: Option<u64>,
    // docs/spec/security.md#public-mode.
    /// The restricted kinds, which no number of this document counts, stored or not, because the request has no token;
    /// `[]` with one.
    pub restricted_kinds: Vec<u16>,
    /// Every stored event of the key is of a kind that a fresh key signs (445, 1059): no author, and in no author
    /// statistic.
    pub one_time_key: bool,
    /// The span of `seen`, `expected` and `share` of each item of `relay_list`: `90d`.
    pub last: String,
    /// The `created_at` of the oldest event of these three numbers, when the author has more than 10,000 events in the
    /// span: then they are of its newest 10,000 alone. Absent when they are of the whole span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    pub checked_from: Option<u64>,
    /// The relays of the current kind 10002, each with the outbox check; null when no kind 10002 is stored at `full`
    /// or `lean`.
    pub relay_list: Option<Vec<DeclaredRelay>>,
    /// The relays where the author's events are found (`author_relay`), the most events first; null when one of the
    /// events was first written on a day without provenance, for a one-time key, and with `events`.
    pub found_on: Option<Vec<FoundOn>>,
    /// On how many relays each event of the last 90 days was seen; null before the first closed day (`not_yet`), for a
    /// one-time key (`not_measured`), when the record names a relay of none of them (`not_recorded`), when there is none
    /// and collect does not run (`not_collected`), and alone when it does not fit the budget of the request
    /// (`over_budget`).
    pub relays_per_event: Option<RelaysPerEvent>,
    /// The newest requests of the author to delete, and what the relays did since; null when none is stored and kind 5 is
    /// not collected (`not_collected`), and it alone when it does not fit the budget of the request (`over_budget`) and
    /// while the locator is incomplete (`not_measured`).
    pub deletions: Option<DeletionRequests>,
    /// The author's events per `created_at` month (`by_author`); null, and it alone, when they do not fit the budget of
    /// the request (`over_budget`) and while the locator is incomplete (`not_measured`).
    pub months: Option<Vec<MonthEvents>>,
    /// The rank in the newest converged run; null with a `rank_state`.
    pub rank: Option<AuthorRank>,
    /// Why `rank` is null; absent beside a rank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "RankState")]
    pub rank_state: Option<RankState>,
    /// The measured counts at the cut of the same run, or at the last closed day without one; null before the first.
    pub counts: Option<AuthorCounts>,
    /// What changed in the follow list; null when no list is stored with its tags.
    pub follows_change: Option<FollowsChange>,
    /// The last insert day, `YYYY-MM-DD`, that is whole in each statistics table of the document: the cut of its counts
    /// and of the outbox check; null before the first one.
    pub complete_to: Option<String>,
    pub missing: Missing,
    pub as_of_ms: i64,
    pub links: Links,
}

/// The events of the author of the last 90 days by the number of relays that this installation saw holding them: at
/// most the newest 2,000 of that time, those that the outbox check can count, whatever became of them since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelaysPerEvent {
    /// The events counted, the newest first: 2,000 at most.
    pub events: u64,
    /// The events of those 90 days, also those over the 2,000.
    pub of_events: u64,
    /// Those of `events` of which the record names no relay (`[storage] provenance`, a prune of the sightings, an
    /// import with none): in no other number here.
    pub not_recorded: u64,
    /// The events by the number of relays, the fewest first, in the shape of `bigbrotr.stats.replication/1`.
    pub buckets: Vec<RelaysBucket>,
    /// The events seen on one relay only.
    pub on_one_relay: u64,
    /// The events with a declared write relay at their `created_at`, by the lists that this installation stored; null, as
    /// `on_no_declared`, with the word of `relay_list` when it has one and no list of that time is stored with its tags.
    pub declared: Option<u64>,
    /// Those of `declared` seen on none of these relays.
    pub on_no_declared: Option<u64>,
}

/// The newest deletion requests of the author, 20 at most, and what the relays did since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionRequests {
    /// The stored deletion requests of the author, also those over the 20.
    pub requests: u64,
    /// The newest first.
    pub items: Vec<DeletionRequest>,
}

/// A deletion request (kind 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionRequest {
    /// The event id of the request, lower-case hex.
    pub id: String,
    pub created_at: u64,
    /// The `e` and `a` tags of the request, also those over the ten of `targets`; null when it is stored without its tags.
    pub named: Option<u64>,
    /// The first ten of them.
    pub targets: Vec<DeletionTarget>,
}

/// What a deletion request names, and the relays that were seen holding it, by what the record says of them after the
/// request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionTarget {
    /// The id of an `e` tag or the coordinate of an `a` tag.
    pub target: String,
    /// The event that it names: for a coordinate its newest version up to the request. Null when no published event of the
    /// author is stored there.
    pub event: Option<String>,
    /// The kind number; null with `event`.
    pub kind: Option<u16>,
    /// Relays that did not return the event when asked after the request, or that hold nothing as old as it since; null
    /// with `event`, as the three below.
    pub not_returned: Option<u64>,
    /// Relays that still gave it after the request. A relay may never have received the request.
    pub still_served: Option<u64>,
    /// Relays of which only an id came after the request: they said that they have the event and were not asked for it.
    pub still_announced: Option<u64>,
    /// The other relays: since the request no copy came from them, and no audit says that they lost it. An answer to a
    /// request for the event by its id is not read here: `bigbrotr.stats.deletion_compliance/1` counts it.
    pub not_known: Option<u64>,
}

/// The current kind 0; `content` is null at `lean` and `meta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Profile {
    /// The event id, lower-case hex.
    pub id: String,
    pub created_at: u64,
    /// The stored versions of the kind 0, the current one included, so never 0.
    pub versions: NonZeroU64,
    /// The content of the event as signed, a JSON text; null at a level that does not keep it.
    pub content: Option<String>,
    pub level: Stored,
}

/// The characters of a text of a profile that a document or a page has: a profile can hold a name of 60 KB (start value).
const DECLARED: usize = 64;

/// What the profile `content` says of its author in `field`, `name` or `nip05`, on one line of at most 64 characters and
/// as the author wrote it: whoever prints it makes it inert. `None`: `content` is no JSON object, or says nothing there.
pub fn declared(content: &str, field: &str) -> Option<String> {
    let said: serde_json::Value = serde_json::from_str(content).ok()?;
    let text = said.get(field)?.as_str()?;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = match line.char_indices().nth(DECLARED) {
        Some((at, _)) => format!("{}…", line.get(..at)?),
        None => line,
    };
    (!cut.is_empty()).then_some(cut)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorEvents {
    /// The stored events that the key signed.
    pub total: u64,
    /// The oldest `created_at` of the events of the key, in Unix seconds.
    pub first_created_at: u64,
    /// The newest `created_at` of the events of the key, in Unix seconds.
    pub last_created_at: u64,
}

/// The events of an author with each mark; an event with two marks counts in both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorMarked {
    /// The author asked to delete it, by its id or its coordinate; null when a kind 5 was stored without its tags.
    pub deletion_requested: Option<u64>,
    /// The author asked every relay to vanish at or after it; null when a kind 62 was stored without its tags.
    pub vanish_requested: Option<u64>,
    /// Its NIP-40 `expiration` is in the past.
    pub expired: u64,
    /// The author published a newer version of it.
    pub replaced: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindEvents {
    /// The kind number.
    pub kind: u16,
    pub events: u64,
    /// The level at which the newest of these events is stored; null when a prune took that event.
    pub level: Option<Stored>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonthEvents {
    /// `YYYY-MM`.
    pub month: String,
    pub events: u64,
}

/// A relay where the author's events are found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FoundOn {
    pub relay: String,
    pub events: u64,
    /// The current `relay_list` holds the relay.
    pub declared: bool,
    /// The share of the relay's (event, relay) pairs that come from authors who list it (`relay_declared`); null
    /// when the relay has no such pair.
    pub declared_share: Option<f64>,
    /// The first insert day, `YYYY-MM-DD`, on which this installation saw an event of the author on the relay.
    pub first_insert_day: String,
}

/// The rank of the author with the run it comes from: an opinion of the seeds of that run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorRank {
    /// The scaled rank, 0 to 100.
    pub rank: u8,
    /// The share of the ranking mass that the key holds, 0 to 1.
    pub score: f64,
    /// 1: the largest score of the run.
    pub position: u32,
    pub run: AuthorRankRun,
}

// docs/spec/statistics.md#rank.
/// The run: its cut, its seeds and the coverage of its graph (`rank_runs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorRankRun {
    pub run: u32,
    /// The cut of the graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    /// The seeds as npubs, in the byte order of their keys.
    pub seeds: Vec<String>,
    /// SHA-256 of the concatenated seed keys in that order, hex.
    pub seeds_hash: String,
    /// The keys of the graph.
    pub nodes: u32,
    /// The nodes whose follow list at the cut has known tags.
    pub listed: u32,
    /// The nodes with no out-edge.
    pub dangling: u32,
    /// The follows between the keys of the graph.
    pub edges: u64,
    /// The passes that the run made over the graph.
    pub passes: u16,
    /// The run ended because the scores no longer moved, not at the limit of passes.
    pub converged: bool,
}

/// Why an author has no rank. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RankState {
    /// `[rank] seeds` is empty.
    #[serde(rename = "no_seeds")]
    NoSeeds,
    #[serde(rename = "no_converged_run")]
    NoConvergedRun,
    // docs/spec/statistics.md#failed.
    /// No run has its keys here, and the last try failed, or a table that it reads did: it is tried again.
    #[serde(rename = "failed")]
    Failed,
    /// The graph needs more than `memory` / 16, so the job does not run.
    #[serde(rename = "over_memory_bound")]
    OverTheMemoryBound,
    /// The keys of the last run are gone, after a restore or a broken part: a new run follows when the statistics are
    /// complete.
    #[serde(rename = "computed_anew")]
    ComputedAnew,
    /// The key follows no one and no one follows it, or it is a one-time key.
    #[serde(rename = "not_in_graph")]
    NotInTheGraph,
}

impl RankState {
    /// What a surface for people says in place of the rank.
    pub fn sentence(self) -> &'static str {
        match self {
            RankState::NoSeeds => "no ranking: set [rank] seeds, for example your own key",
            RankState::NoConvergedRun => "no converged run yet",
            RankState::Failed => "no ranking: the count of it failed, and it is tried again",
            RankState::OverTheMemoryBound => "the follow graph is over the memory bound",
            RankState::ComputedAnew => {
                "computed anew, back some minutes after the statistics are complete"
            }
            RankState::NotInTheGraph => "not in the follow graph",
        }
    }
}

/// The measured counts of the author, with a rank or without. A count that is not known is null, never 0, with its
/// word in `missing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorCounts {
    /// `YYYY-MM-DD`.
    pub as_of: String,
    /// The authors whose current follow list names the key.
    pub followers: Option<u64>,
    /// The current public kind 10000 lists that name the key.
    pub muted_by: Option<u64>,
    /// The reports that name the key.
    #[schemars(title = "Reports received")]
    pub reports_recd: Option<u64>,
    /// The reports that the key signed.
    pub reports_sent: Option<u64>,
    /// Every kind 1 event.
    pub notes: Option<u64>,
    /// The part of `notes` that answers another event.
    pub replies: Option<u64>,
    /// The reactions to the events of the key.
    #[schemars(title = "Reactions received")]
    pub reactions_recd: Option<u64>,
    /// Null as well when the key has no stored event.
    pub first_created_at: Option<u64>,
}

/// The followers that the author gained and lost since a day (`follow_span`); only the stored versions of a kind 3
/// count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FollowsChange {
    /// `YYYY-MM-DD`.
    pub since: String,
    /// The keys that follow the author now and did not follow it then.
    pub gained: u64,
    /// The keys that followed the author then and do not follow it now.
    pub lost: u64,
}

/// The marker of a relay in a kind 10002 (NIP-65); `""` is no marker: read and write. A closed list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum Marker {
    #[serde(rename = "")]
    None,
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "write")]
    Write,
}

/// Why `share` is null, in the order of the outbox check: the first that holds. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutboxReason {
    /// A `read` relay; the counts are null.
    NotDeclaredForWrites,
    /// No session of the relay in the 90 days, and no check of collect; the counts are null.
    NotCollected,
    /// The record holds no event of the span that names the relay as a write relay and that the relay still has to hold:
    /// the current version, neither deleted nor expired; the counts are 0.
    NoEvents,
    /// Such events exist, and provenance was off on or after the insert day of each, so no relay of a copy was written
    /// then; the counts are 0.
    NotRecorded,
    /// Recorded events exist, and a prune or `keep` removed each or its month; the counts are 0.
    Removed,
    /// Events that are not removed exist, and no session of the relay proves one of them; the counts are 0.
    NotCovered,
    /// Covered events exist, and all are below a retention horizon of the relay; the counts are 0.
    BelowRetention,
    /// The list came after the last closed insert day, or no day is closed: the next daily job checks it; the counts are
    /// null.
    NotYet,
    /// The check did not fit the budget of the request; the counts are null.
    OverBudget,
}

// docs/spec/api.md#res-author.
/// One relay of the current relay list of the author. A null count, a count of 0 and a null share each come with their
/// reason.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeclaredRelayFields {
    pub relay: String,
    pub marker: Marker,
    /// The events of `expected` with a sighting on the relay, at the time of the request.
    pub seen: Option<u64>,
    /// The author's events of the 90 days before the cut, or of the newest 10,000 of them (`checked_from`), that the relay
    /// was expected to hold and still has to: a version that is not the current one, a deleted event, an expired one and a
    /// request to vanish are in neither number.
    pub expected: Option<u64>,
    /// `seen / expected`; null with a `reason`.
    pub share: Option<f64>,
    pub reason: Option<OutboxReason>,
    /// The `created_at` of the first stored list version, of the current run of versions, that names the relay
    /// (`write_relay_span`); null for a relay of the `read` marker, which that table does not hold.
    pub declared_since: Option<u64>,
}

// docs/spec/api.md#res-author.
/// One relay of the current relay list of the author. A null count, a count of 0 and a null share each come with their
/// reason.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "DeclaredRelayFields", into = "DeclaredRelayFields")]
pub struct DeclaredRelay(DeclaredRelayFields);

impl DeclaredRelay {
    /// The URL is in no rule of the counts, so it can change alone.
    pub(super) fn relay_mut(&mut self) -> &mut String {
        &mut self.0.relay
    }
}

impl Deref for DeclaredRelay {
    type Target = DeclaredRelayFields;

    fn deref(&self) -> &DeclaredRelayFields {
        &self.0
    }
}

impl From<DeclaredRelay> for DeclaredRelayFields {
    fn from(d: DeclaredRelay) -> DeclaredRelayFields {
        d.0
    }
}

impl TryFrom<DeclaredRelayFields> for DeclaredRelay {
    type Error = OutboxError;

    fn try_from(f: DeclaredRelayFields) -> Result<DeclaredRelay, OutboxError> {
        let bad = |why: &'static str| {
            Err(OutboxError {
                relay: f.relay.clone(),
                reason: f.reason,
                why,
            })
        };
        // Order 1: a `read` relay is never counted, and only a `read` relay has this reason.
        if (f.marker == Marker::Read) != (f.reason == Some(OutboxReason::NotDeclaredForWrites)) {
            return bad(
                "the reason not_declared_for_writes goes with the marker read, and only with it",
            );
        }
        match f.reason {
            Some(
                OutboxReason::NotDeclaredForWrites
                | OutboxReason::NotCollected
                | OutboxReason::NotYet
                | OutboxReason::OverBudget,
            ) => {
                if f.seen.is_some() || f.expected.is_some() || f.share.is_some() {
                    return bad("the counts and the share are null");
                }
            }
            Some(
                OutboxReason::NoEvents
                | OutboxReason::NotRecorded
                | OutboxReason::Removed
                | OutboxReason::NotCovered
                | OutboxReason::BelowRetention,
            ) => {
                if f.seen != Some(0) || f.expected != Some(0) || f.share.is_some() {
                    return bad("the counts are 0 and the share is null");
                }
            }
            None => match (f.seen, f.expected, f.share) {
                (Some(seen), Some(expected), Some(share))
                    if expected > 0 && seen <= expected && (0.0..=1.0).contains(&share) => {}
                _ => {
                    return bad("expected is above 0, seen at most it, and the share from 0 to 1");
                }
            },
        }
        Ok(DeclaredRelay(f))
    }
}

/// An outbox check whose counts do not fit its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxError {
    pub relay: String,
    pub reason: Option<OutboxReason>,
    pub why: &'static str,
}

impl fmt::Display for OutboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.reason {
            None => "null",
            Some(OutboxReason::NotDeclaredForWrites) => "not_declared_for_writes",
            Some(OutboxReason::NotCollected) => "not_collected",
            Some(OutboxReason::NoEvents) => "no_events",
            Some(OutboxReason::NotRecorded) => "not_recorded",
            Some(OutboxReason::Removed) => "removed",
            Some(OutboxReason::NotCovered) => "not_covered",
            Some(OutboxReason::BelowRetention) => "below_retention",
            Some(OutboxReason::NotYet) => "not_yet",
            Some(OutboxReason::OverBudget) => "over_budget",
        };
        write!(f, "{}: with the reason {reason}, {}", self.relay, self.why)
    }
}

impl std::error::Error for OutboxError {}
