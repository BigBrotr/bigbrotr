//! The relay documents (docs/spec/api.md#res-relays, docs/spec/api.md#res-relay): the relay list with the registry
//! counts, one relay, and the pages of its sessions and its checks. A field whose source comes in a later stage is
//! `null` until then; the census defines the check fields (docs/spec/census.md#reading).

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    ArrivedFirst, CheckStatus, Cost, DeclaredBy, DmWithoutAuth, GoneByCause, Health, HistoryReach,
    Links, Missing, Network, RelayAccess, RelayKeeps, RelayState, RelayWrites, SelfLink,
    every_key_required, present,
};
use crate::num::float;
use crate::relay_state::{CheckReason, Failing, NotAsked, Words};
use crate::session::Status;
use crate::{Access, Class, Method};

use super::page::costed;
format_word!(RelaysFormat, "bigbrotr.relays/1");
format_word!(RelayFormat, "bigbrotr.relay/1");
format_word!(SessionsFormat, "bigbrotr.sessions/1");
format_word!(ChecksFormat, "bigbrotr.checks/1");
format_word!(RelayCountsFormat, "bigbrotr.relay_counts/1");
format_word!(Nip11Format, "bigbrotr.nip11/1");
format_word!(Nip11DocFormat, "bigbrotr.nip11_doc/1");
costed!(RelaysDoc: cost, SessionsDoc: cost, ChecksDoc: cost, Nip11VersionsDoc: cost);

/// A page of the relays that match a filter, with the registry totals whatever the filter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelaysDoc {
    pub format: RelaysFormat,
    /// Which relays the list holds: that of the filter, or the start value.
    pub scope: RelayScope,
    /// The exact number of relays that match the filter.
    pub matching: u64,
    pub counts: RegistryCounts,
    pub items: Vec<RelayItem>,
    pub next: Option<String>,
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

/// The registry totals; a relay is a URL, so the distinct addresses stand beside every relay count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegistryCounts {
    /// The relays that this installation collects from.
    pub collected: u64,
    /// The relays of the registry, the aliases with them.
    pub known: u64,
    /// Collected relays whose run of refused rounds is shorter than 7 days.
    pub paused: u64,
    /// Collected relays whose run is 7 days or more.
    pub refusing: u64,
    /// Rows of the candidate queue.
    pub candidates: u64,
    /// The other URLs of a relay that is counted under its own.
    pub aliases: u64,
    pub addresses: AddressCounts,
}

/// The distinct addresses that the latest `open` of the relays connected to; those in the CDN ranges apart. Null while no
/// check of one of these relays has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct AddressCounts {
    /// The addresses of the relays that this installation collects from, without those of a CDN.
    pub collected: Option<u64>,
    /// The addresses of these relays in the ranges of a CDN.
    pub collected_cdn: Option<u64>,
    /// The addresses of every relay of the registry, without those of a CDN.
    pub known: Option<u64>,
    /// The addresses of these relays in the ranges of a CDN.
    pub known_cdn: Option<u64>,
}

/// Which relays a list or a count holds. A closed list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelayScope {
    /// The relays with `collected` true.
    #[default]
    Collected,
    /// Every relay of the registry.
    Known,
}

/// The field whose values `bigbrotr.relay_counts/1` counts the relays by. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelaysBy {
    State,
    Health,
    Network,
    /// `cdn` for a relay on an address in the CDN ranges, never a country.
    Country,
}

/// The relays of a filter by the values of one field, the value of the most relays first and `null` last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RelayCountsDoc {
    pub format: RelayCountsFormat,
    pub by: RelaysBy,
    pub scope: RelayScope,
    pub items: Vec<RelayCount>,
    /// The relays that match the filter: the sum of the items.
    pub total: u64,
    /// The distinct addresses of all of them outside the CDN ranges: an address that two values share counts once here.
    /// Null while no check of one of them has ended, as each count of addresses.
    pub addresses: Option<u64>,
    /// Their addresses in the CDN ranges.
    pub addresses_cdn: Option<u64>,
    /// The relays of each scope, whatever the filter.
    pub scopes: ScopeCounts,
    pub as_of_ms: i64,
    pub links: Links,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RelayCount {
    /// Null for the relays without a value.
    pub value: Option<String>,
    pub relays: u64,
    pub addresses: Option<u64>,
    pub addresses_cdn: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScopeCounts {
    /// The relays that this installation collects from.
    pub collected: u64,
    /// The relays of the registry, the aliases with them.
    pub known: u64,
}

/// One relay of the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayItem {
    #[serde(rename = "relay")]
    pub url: String,
    pub network: Network,
    pub state: RelayState,
    /// The reason of the latest state change (`validated`, `down-7d`, `refused-30d`, …).
    pub state_reason: String,
    /// How the last rounds went; null while the census does not run, with `not_measured` in `missing`.
    pub health: Option<Health>,
    /// Why no role of this installation asks the relay: `imported` (an import brought it, and nothing has checked it) or
    /// `network_off` (its network is not in `[collect] networks`); null for a relay that is asked, for an alias and for a
    /// blocked relay.
    pub not_asked: Option<NotAsked>,
    /// The first failed round of a relay that is `down` or `dormant`, with no answer since; null for any other relay.
    pub down_since_ms: Option<i64>,
    /// The failed checks of the last 24 h of a relay that is `up`; null with none.
    pub failing: Option<Failing>,
    /// Collect reads the relay now.
    pub collected: bool,
    /// What collect asked the relay for; null for a relay that is not collected.
    pub live: Option<LiveSocket>,
    /// Null before the probe.
    pub class: Option<Class>,
    /// The software that the relay names; null when it names none.
    pub software: Option<String>,
    /// The version of the software that the relay names; null when it names none.
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    /// The NIPs whose behaviour this installation saw.
    pub tested_nips: Vec<u16>,
    /// What the relay asks before it serves; null, with `not_measured` in `missing`, when nothing says that it asks and no
    /// check read it: a document that states no demand is no proof that the relay serves.
    pub access: Option<RelayAccess>,
    /// What the relay did with the event of the write probe; null, with `not_tested` in `missing`, when the probe made
    /// no write there in 30 days.
    pub writes: Option<RelayWrites>,
    /// How far back the relay goes, measured and declared.
    pub keeps: Option<RelayKeeps>,
    /// The authors that name the relay in their relay list; null before the first count.
    pub declared_by: Option<DeclaredBy>,
    /// The direct messages that the relay gave with no login; null when it gave none.
    #[schemars(title = "Direct messages without AUTH")]
    pub dm_without_auth: Option<DmWithoutAuth>,
    /// The median `ms` of the `ok` census `open` checks of the last 24 h.
    pub open_p50_ms: Option<u64>,
    /// When the census checked the relay last, in Unix milliseconds; null before the first check.
    #[schemars(title = "Last check")]
    pub last_check_ms: Option<i64>,
    /// The reason of the latest check that ran when it is `fail` or `unknown`.
    pub last_check_reason: Option<String>,
    /// The country of the address of the latest `geo` check, ISO 3166 alpha-2; null when it is not measured and for an
    /// address of a CDN.
    pub country: Option<String>,
    /// The provider when the address is in the ranges of a CDN; null for any other address.
    #[schemars(title = "CDN")]
    pub cdn: Option<String>,
    /// The events of the last 30 days that this installation saw on the relay.
    #[schemars(title = "Seen 30d")]
    pub events_30d: Option<u64>,
    /// The events of the record that were seen on the relay, those that an import says included, up to the last closed day.
    /// Only where collect does not run, and with `sort=events`; null there when it is not known, with the word in `missing`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(title = "Seen", with = "Option<u64>")]
    pub events: Option<Option<u64>>,
    /// The events seen on this relay and on no other in the last complete month; null when they are not counted.
    #[schemars(title = "On no other")]
    pub seen_on_no_other: Option<SeenOnNoOther>,
    /// The events that the relay dropped in the last complete month, and the ids that were audited in it; null when they
    /// are not counted.
    pub removals: Option<Removals>,
    /// What collect asked the relay for; null for a relay that is not collected.
    pub history: Option<History>,
    /// The reach of the relay in the window; null when it is not measured.
    pub reach: Option<Reach>,
    pub missing: Missing,
    // docs/spec/api.md#access.
    /// Null for a relay with a secret path, for every caller but an `ops` token.
    pub links: Option<SelfLink>,
}

// docs/spec/collect.md#backoff.
/// The socket of collect at a relay, from the status that collect writes every 10 s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveSocket {
    /// `probe` (also before collect wrote a status), `connected`, `backoff` (it waits after a failure), `refused` (its
    /// host is paused), `spent` (the shared budget of new connections of the relay or of its host is spent) or `revisit`
    /// (no live socket: a visit a day).
    pub socket: String,
    /// Failed attempts in a row.
    pub attempts: u32,
    /// The end of the wait: of the backoff, of the pause of a refused host, or for the next new connection. Null when no
    /// attempt waits.
    pub next_attempt_ms: Option<i64>,
    /// The reason word of the last failure or refusal (`dns`, `tls`, `http`, `rate-limited`, …).
    pub last_error: Option<String>,
    /// The first refused round of the current run of refusals; null outside a run.
    pub refused_since_ms: Option<i64>,
}

// docs/spec/api.md#denominators.
/// The events of the last complete month seen on this relay and on no other collected relay, with the coverage of the
/// month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SeenOnNoOther {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    pub events: u64,
    /// The part of the events of the month seen on the relay that these are, 0 to 1.
    pub share: f64,
    /// Whether the author declares this relay as a write relay at `created_at`.
    pub declared: YesNoUnknown,
    // docs/spec/api.md#denominators.
    /// Null, as the three fields after it, for a month that has no denominators: history does not ask for it.
    pub relays_covered: Option<u64>,
    pub relays_collected: Option<u64>,
    // docs/spec/statistics.md#coverage.
    /// Null also when the collected relays have no events in the 3 months before.
    pub weighted_share: Option<f64>,
    pub low_coverage: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct YesNoUnknown {
    /// The events whose author declares it.
    pub yes: u64,
    /// The events whose author does not declare it.
    pub no: u64,
    /// The events for which no stored list of the author tells.
    pub unknown: u64,
}

/// The removals of a relay in one month as given; `Removals::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RemovalFields {
    /// `YYYY-MM` of the audit.
    pub month: String,
    /// The events that the relay dropped with every older one: they were older than it keeps.
    pub retention: u64,
    /// The events that the relay dropped after a newer version came.
    pub superseded: u64,
    /// The events that the relay dropped after a deletion or vanish request; null while the targets of these requests are
    /// not known here, and those events are then in `expired` or `unexplained`.
    pub deleted: Option<u64>,
    /// The events that the relay dropped after their expiration time.
    pub expired: u64,
    /// The events that the relay dropped for no cause that this installation can show.
    pub unexplained: u64,
    /// The `back` transitions.
    pub back: u64,
    /// The ids that the audit compared on the relay in that month, one pass per window.
    pub audited: u64,
    /// `unexplained / audited`, the only share; null with `audited` 0, which the surfaces print "not asked again yet".
    pub unexplained_share: Option<f64>,
}

// docs/spec/statistics.md#relay-removal-month.
/// The events that the relay stopped serving in a month, by cause, those that came `back`, and the ids that were
/// audited.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "RemovalFields", into = "RemovalFields")]
pub struct Removals(RemovalFields);

impl Removals {
    /// The removals of `month`: the copies gone by cause, the `back` transitions and the ids audited, with
    /// `unexplained_share` = `unexplained / audited`, null when `audited` is 0.
    pub fn new(month: String, gone: &GoneByCause, back: u64, audited: u64) -> Removals {
        Removals(RemovalFields {
            month,
            retention: gone.retention,
            superseded: gone.superseded,
            deleted: gone.deleted,
            expired: gone.expired,
            unexplained: gone.unexplained,
            back,
            audited,
            unexplained_share: (audited > 0).then(|| float(gone.unexplained) / float(audited)),
        })
    }
}

impl Deref for Removals {
    type Target = RemovalFields;

    fn deref(&self) -> &RemovalFields {
        &self.0
    }
}

impl From<Removals> for RemovalFields {
    fn from(r: Removals) -> RemovalFields {
        r.0
    }
}

impl TryFrom<RemovalFields> for Removals {
    type Error = RuleError;

    fn try_from(r: RemovalFields) -> Result<Removals, RuleError> {
        let holds = match r.unexplained_share {
            None => r.audited == 0,
            Some(share) => r.audited > 0 && share >= 0.0,
        };
        if !holds {
            return Err(RuleError(
                "removals: a share of 0 or more exactly when audited is above 0",
            ));
        }
        Ok(Removals(r))
    }
}

/// The relay's `req` and `neg` sessions in short.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct History {
    #[serde(flatten)]
    pub reach: HistoryReach,
    /// The status of the latest closed history session, which no window that the operator asked is; null with none.
    pub last_status: Option<Status>,
}

/// The relay's item of `/v1/stats/relay-reach` with the default read parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reach {
    /// The reachable seconds over the measured ones.
    pub reachable_share: f64,
    /// The seconds of the window that were judged, reachable or not.
    #[schemars(title = "Measured time")]
    pub measured_s: u64,
    /// The seconds of the window that were not judged.
    #[schemars(title = "Not measured")]
    pub unknown_s: u64,
    /// The place of the share among the relays of the network of the relay, from 1; relays with one share have one place.
    pub place: u64,
    /// The relays of the network that have a share.
    pub places: u64,
}

/// One relay: what the census measured and what collect does with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayDoc {
    pub format: RelayFormat,
    #[serde(rename = "relay")]
    pub url: String,
    /// The number of the relay in the registry, which logs and notifications print; never used again for another URL.
    pub relay_id: u32,
    pub network: Network,
    pub state: RelayState,
    /// Why the relay is in its state, as `down-7d`.
    pub state_reason: String,
    /// How the last rounds went; null while the census does not run, with `not_measured` in `missing`.
    pub health: Option<Health>,
    /// Why no role of this installation asks the relay: `imported` (an import brought it, and nothing has checked it) or
    /// `network_off` (its network is not in `[collect] networks`); null for a relay that is asked, for an alias and for a
    /// blocked relay.
    pub not_asked: Option<NotAsked>,
    /// The first failed round of a relay that is `down` or `dormant`, with no answer since; null for any other relay.
    pub down_since_ms: Option<i64>,
    /// The failed checks of the last 24 h of a relay that is `up`; null with none.
    pub failing: Option<Failing>,
    // docs/spec/census.md#seen-by.
    /// Of a relay that is `down`: the other monitors that saw it up in the last 24 h. Null for any other relay.
    pub seen_up_by: Option<u64>,
    /// This installation collects events from the relay.
    pub collected: bool,
    pub class: Option<Class>,
    /// The most events that the relay gives in one answer, found from its answers to this installation; null when it cut
    /// none. `latest.nip11.limitation.max_limit` is what the relay declares.
    pub page: Option<u32>,
    /// The addresses that the relay map counts under this relay.
    pub aliases: Vec<String>,
    /// The URL that differs only in the scheme, when it is a relay of the registry that is not an alias.
    pub twin: Option<String>,
    // docs/spec/census.md#alias-row.
    /// The target that the registry keeps for this alias (`alias_of`); null unless `state` is `alias`.
    pub alias_of: Option<String>,
    /// When the last test, an import or the operator said so, in Unix milliseconds; null unless `state` is `alias`.
    pub alias_at_ms: Option<i64>,
    /// How the relay came into the registry.
    pub discovered: Discovered,
    pub refused: Refused,
    pub limited: Limited,
    // docs/spec/census.md#scope.
    // docs/spec/collect.md#backoff.
    // docs/spec/census.md#scope, docs/spec/collect.md#backoff: a `down` relay that collect reads keeps its pace, that of the run that ended.
    /// How often the census asks the relay and why; null for a relay that it does not check.
    pub pace: Option<Pace>,
    /// What collect asked the relay for; null for a relay that is not collected.
    pub live: Option<Live>,
    pub received: Received,
    /// The firing alerts about the relay.
    pub alerts: Vec<RelayAlert>,
    pub latest: Latest,
    /// The NIPs that a check of this installation saw at work.
    pub tested_nips: Vec<u16>,
    /// What the relay asks before it serves; null, with `not_measured` in `missing`, when nothing says that it asks and no
    /// check read it: a document that states no demand is no proof that the relay serves.
    pub access: Option<RelayAccess>,
    /// What the relay did with the event of the write probe; null, with `not_tested` in `missing`, when the probe made
    /// no write there in 30 days.
    pub writes: Option<RelayWrites>,
    /// How far back the relay goes, measured and declared.
    pub keeps: Option<RelayKeeps>,
    /// The authors that name the relay in their relay list; null before the first count.
    pub declared_by: Option<DeclaredBy>,
    /// The direct messages that the relay gave with no login; null when it gave none.
    #[schemars(title = "Direct messages without AUTH")]
    pub dm_without_auth: Option<DmWithoutAuth>,
    pub latency: Latency,
    /// The last 30 closed UTC days.
    pub health_days: Option<Vec<HealthDay>>,
    pub open_success: OpenSuccess,
    /// The reach of the relay in the window; null when it is not measured.
    pub reach: Option<Reach>,
    /// Null for an alias and for a relay with no count on the UTC day of the read.
    pub asked: Option<Asked>,
    /// What collect asked the relay for; null for a relay that is not collected.
    pub collection: Option<Collection>,
    pub missing: Missing,
    pub as_of_ms: i64,
    pub links: RelayLinks,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Discovered {
    /// When the URL was found first, in Unix milliseconds.
    pub at_ms: i64,
    /// Where the URL came from: `seed`, `operator`, `directory`, or the kind of source that named it.
    pub source: String,
}

// docs/spec/data.md#postgresql: the day counters of `relay_status`.
/// What this installation asked of the relay on the current UTC day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Asked {
    /// The UTC day of the counts, as `2026-12-09`.
    pub day: String,
    /// The new connection attempts of every role and of the command line, also the refused and the failed ones.
    pub connections: u64,
    /// The requests that this installation sent to the relay.
    pub requests: u64,
    /// The bytes that the relay served to history sessions.
    pub history_bytes: u64,
    /// The refusals by answer: the HTTP status (`401`, `402`, `403`, `429`, `451`, `503`), `rate-limited`, `blocked`,
    /// `notice_rate`, `notice_limit`, `notice_slow`; an answer with no refusal has no key.
    pub refusals: BTreeMap<String, u64>,
}

// docs/spec/census.md#refused.
/// The refusals of the relay in 7 days and the pause in force.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Refused {
    pub last: String,
    /// The refused rounds of the span.
    pub count: u64,
    pub by: RefusedBy,
    /// The last time that the relay asked for a login (NIP-42) in the place of an event, in Unix milliseconds; null when
    /// it gave something since, or never asked.
    pub login_ms: Option<i64>,
    /// The last refusal, in Unix milliseconds; null with none.
    pub last_ms: Option<i64>,
    /// The end of the pause of the host, in Unix milliseconds; null when it is not paused.
    pub paused_until_ms: Option<i64>,
    /// The first refused round of the current run; null when the last round was not refused.
    pub since_ms: Option<i64>,
    /// Null with no run.
    pub words: Option<Words>,
    /// The last refused answer with its kept headers.
    pub answer: Option<RefusedAnswer>,
}

/// What the relay said no to in the span, by word: in the checks of the census and in the sessions of collect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedBy {
    /// It asks for a login: HTTP 401, `auth-required:`, `restricted:`.
    pub login: u64,
    /// Too many requests: HTTP 429, 503 with `Retry-After`, `rate-limited:`, a rate `NOTICE`.
    pub rate: u64,
    /// HTTP 402, `payment-required:`.
    pub payment: u64,
    /// HTTP 403 or 451, `blocked:`.
    pub blocked: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedAnswer {
    /// Whether the relay closed the read with `blocked:`.
    pub blocked: bool,
    /// Null for a refusal that is no HTTP answer (`CLOSED` with `rate-limited:` or `blocked:`, a rate `NOTICE`).
    pub http_status: Option<u16>,
    /// The `Retry-After` header of the answer; null with none.
    pub retry_after: Option<String>,
    /// The `Server` header of the answer; null with none.
    pub server: Option<String>,
    /// The `cf-mitigated` header of the answer; null with none.
    #[schemars(title = "Cloudflare action")]
    pub cf_mitigated: Option<String>,
    /// The `Via` header of the answer; null with none.
    pub via: Option<String>,
}

/// The `limited` rounds of the relay in the window as given; `Limited::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitedRounds {
    /// The span up to now that is counted, as `24h`.
    pub last: String,
    // docs/spec/census.md#health-evidence.
    /// The rounds of the census whose outcome is `limited`, those of `open_success` in this span.
    pub count: u64,
    /// The answer of the last of them; null with `count` 0.
    pub answer: Option<LimitedAnswer>,
}

// docs/spec/census.md#reading.
/// The rounds of the last 24 hours in which the relay answered that this installation asks too much, with the last such
/// answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "LimitedRounds", into = "LimitedRounds")]
pub struct Limited(LimitedRounds);

impl Deref for Limited {
    type Target = LimitedRounds;

    fn deref(&self) -> &LimitedRounds {
        &self.0
    }
}

impl From<Limited> for LimitedRounds {
    fn from(l: Limited) -> LimitedRounds {
        l.0
    }
}

impl TryFrom<LimitedRounds> for Limited {
    type Error = RuleError;

    fn try_from(l: LimitedRounds) -> Result<Limited, RuleError> {
        if (l.count == 0) != l.answer.is_none() {
            return Err(RuleError(
                "limited: an answer exactly when the count is above 0",
            ));
        }
        if let Some(a) = &l.answer {
            // The dial guard wins: an address it blocks is never a `limited` round (census.md#health-evidence).
            if a.reason == CheckReason::BlockedAddress {
                return Err(RuleError("limited: blocked-address is never limited"));
            }
            // census.md#check-result: `http_status` with the reason `http`, the kept headers with an HTTP answer.
            if a.http_status.is_some() != (a.reason == CheckReason::Http) {
                return Err(RuleError(
                    "limited: an HTTP status comes with the reason http",
                ));
            }
            if a.retry_after.is_some() && a.http_status.is_none() {
                return Err(RuleError("limited: Retry-After comes with an HTTP answer"));
            }
        }
        Ok(Limited(l))
    }
}

// docs/spec/census.md#check-result.
/// What the new connection of a `limited` round got, as its `checks` row keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitedAnswer {
    pub reason: CheckReason,
    /// The HTTP status of the upgrade answer when the reason is `http`.
    pub http_status: Option<u16>,
    /// The `Retry-After` header of that answer; null without it.
    pub retry_after: Option<String>,
}

/// The pace of the relay as given; `Pace::try_from` checks it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaceFields {
    // docs/spec/census.md#pace.
    /// The interval of the check of this relay and the facts of its host that set it.
    pub interval_s: u32,
    // docs/spec/census.md#cadence.
    /// The interval before the ceiling of the host, in seconds: 1800 for an `active` relay that is not down, a step of
    /// the retry ladder for a `down` one, 86400 for a `dormant` relay and for one that refuses for 7 days.
    pub base_interval_s: u32,
    /// The host ceiling of the connection budget lengthened the interval.
    pub stretched: bool,
    /// The host whose connections the budget counts, after the URL rules.
    pub host: String,
    /// The `active` relays of `host`.
    pub host_active_relays: u64,
    /// New connections per host in an hour, from all roles together.
    pub host_ceiling_per_h: u32,
}

// docs/spec/census.md#pace, step 2.
// docs/spec/census.md#pace.
/// The interval of the check of this relay and the facts of its host that set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "PaceFields", into = "PaceFields")]
pub struct Pace(PaceFields);

impl Deref for Pace {
    type Target = PaceFields;

    fn deref(&self) -> &PaceFields {
        &self.0
    }
}

impl From<Pace> for PaceFields {
    fn from(p: Pace) -> PaceFields {
        p.0
    }
}

impl TryFrom<PaceFields> for Pace {
    type Error = RuleError;

    fn try_from(p: PaceFields) -> Result<Pace, RuleError> {
        if p.interval_s < p.base_interval_s {
            return Err(RuleError(
                "pace: the host ceiling never shortens the interval",
            ));
        }
        if p.stretched != (p.interval_s > p.base_interval_s) {
            return Err(RuleError(
                "pace: stretched exactly when the interval is longer than the base",
            ));
        }
        Ok(Pace(p))
    }
}

/// The fields of a relay document section that break the rule of its spec section; the text names the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleError(pub &'static str);

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for RuleError {}

/// The collect side of the relay at the time of the read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Live {
    /// The socket state of its `relay_status` row.
    pub socket: String,
    /// Why collect keeps no live connection to it, by rule: a limit, `live_budget`, `address_cap` or `traffic_limit`; or what
    /// it refuses, until a probe says otherwise, `auth_required`, `blocked` or `broad_filters_refused`; else null.
    pub no_live: Option<String>,
    pub sockets: Sockets,
    /// The open live session; null when none is open.
    pub session: Option<u64>,
    /// The start of the open live session, in Unix milliseconds; null when none is open.
    pub since_ms: Option<i64>,
}

impl Live {
    /// What the relay refuses, so that no live connection goes out before its next probe: `lets only a known key read`.
    pub fn refuses(&self) -> Option<&'static str> {
        refuses_live(self.no_live.as_deref())
    }
}

/// What a relay with this word of `Live::no_live` refuses, for a person; `None` for one that a limit keeps out of live, or
/// nothing.
// Not a parser: `no_live` is a word that collect wrote in a column with a CHECK, compared with three constants.
pub fn refuses_live(no_live: Option<&str>) -> Option<&'static str> {
    match no_live? {
        "auth_required" => Some("lets only a known key read"),
        "blocked" => Some("blocked the last live question"),
        "broad_filters_refused" => Some("refuses a question for all events"),
        _ => None,
    }
}

/// The live and history subscriptions open to the relay, at most one of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sockets {
    /// The connections with a live subscription that are open.
    pub live: u8,
    /// The connections for history that are open.
    pub history: u8,
}

/// The copies the relay sent. A session that is open counts with its number of the last status row of collect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Received {
    /// `found` of its sessions that ended in the last 24 h or are open.
    pub last_24h: u64,
    /// The copies since the first session.
    pub total: u64,
    /// The copies that were not admitted.
    pub rejected: u64,
    /// `remote_ids` of its `neg` sessions: the ids that its lists held, which are no copies. An id that two sessions
    /// compared counts twice.
    pub announced: Announced,
    /// The open sessions with no number yet: what they bring is in no other count here.
    pub open_sessions: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Announced {
    /// The ids listed in the last 24 hours.
    pub last_24h: u64,
    /// The ids listed since the first session.
    pub total: u64,
}

/// A firing alert whose subject is this relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayAlert {
    /// The name of the alert.
    pub name: String,
    pub since_ms: i64,
    /// What was measured, for people.
    pub value: String,
}

// docs/spec/census.md#reading.
/// The latest result of each check type; null when it never ran (`write` with the probe off, `net` and `geo` without a
/// database). A check that is not `ok` carries its `reason` and `reason_text`, both absent after an `ok` (a write `ok`
/// after AUTH keeps the reason `after-auth`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Latest {
    pub open: Option<OpenCheck>,
    pub read: Option<ReadCheck>,
    pub write: Option<WriteProbe>,
    pub nip11: Option<Nip11Check>,
    pub ssl: Option<SslCheck>,
    /// The latest `dns` check; null before the first.
    pub dns: Option<DnsCheck>,
    pub http: Option<HttpCheck>,
    pub net: Option<NetCheck>,
    pub geo: Option<GeoCheck>,
}

/// TCP connect to upgrade, from this installation; a phase not reached is null, never 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    /// The word for what went wrong; absent after an `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The time from the first step to the open connection, in milliseconds; null when it did not open.
    #[schemars(title = "Open time")]
    pub ms: Option<u64>,
    /// `v4` or `v6`.
    pub family: Option<String>,
    pub ip: Option<String>,
    /// The provider when the address is in the CDN ranges.
    pub cdn: Option<String>,
    /// The time of each step of the connection.
    pub phases_ms: Phases,
    /// The TCP outcome of each family.
    pub tcp_v4: Option<String>,
    /// How a connection over IPv6 went; null when the relay has no IPv6 address.
    #[schemars(title = "TCP over IPv6")]
    pub tcp_v6: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Phases {
    /// The time to find the address of the host, in milliseconds.
    pub dns: Option<u64>,
    /// The time to connect to the address, in milliseconds.
    pub tcp: Option<u64>,
    /// The time to agree on the encryption, in milliseconds; null without one.
    pub tls: Option<u64>,
    /// The time from the HTTP request to the open WebSocket, in milliseconds.
    pub upgrade: Option<u64>,
}

/// `["REQ", <sub>, {"limit":1}]` on the `open` socket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The time from the request to the first answer, in milliseconds; null with no answer.
    #[schemars(title = "Read time")]
    pub ms: Option<u64>,
    /// Events before `EOSE` as the `read` row keeps them (`UInt32`): the census also counts a relay that sends more
    /// than the `limit` of 1.
    pub events: Option<u32>,
}

// docs/spec/census.md#write-probe.
/// The three facts of the write probe, each the latest row of its check type; null when that check has no row yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WriteProbe {
    /// `retained`: the probe event of the day before is still served, with its age.
    pub retained: Option<ProbeCheck>,
    /// `write`: the relay's answer to the new probe event.
    pub accepted: Option<ProbeCheck>,
    /// `stored`: the new probe event read back on a second connection.
    pub stored: Option<ProbeCheck>,
}

/// One row of the write probe: `write`, `stored` or `retained`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProbeCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// `write`: EVENT sent to `OK`; null when not reached.
    pub ms: Option<u64>,
    /// The id of the probe event, lower-case hex.
    pub probe_event: Option<String>,
    /// `retained`: the age of the event found; null for the other two.
    pub probe_age_s: Option<u32>,
}

/// The NIP-11 fields as the relay states them, and the conformance errors of the rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11Check {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The software that the relay names; null when it names none.
    pub software: Option<String>,
    /// The version of the software that the relay names; null when it names none.
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    pub limitation: Option<Limitation>,
    /// What the relay says it keeps, by kind; null when it says nothing.
    pub retention: Option<Vec<RetentionEntry>>,
    /// The rules that the information document breaks; empty when it breaks none.
    pub conformance_errors: Vec<String>,
    /// The version of the rules that judged the document.
    pub rule_version: u32,
}

// docs/spec/census.md#checks.
/// The limits that the relay states in its information document, and no other key; a field with an error is absent,
/// never guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Limitation {
    /// The most events that the relay sends for one filter.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_limit: Option<u64>,
    /// The largest message, in bytes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_message_length: Option<u64>,
    /// The most open subscriptions of one connection.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_subscriptions: Option<u64>,
    /// The most tags of an event.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_event_tags: Option<u64>,
    /// The longest content of an event, in characters.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_content_length: Option<u64>,
    /// The least proof of work of an event, in bits.
    #[schemars(title = "Least proof of work")]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub min_pow_difficulty: Option<u64>,
    /// The relay asks for authentication before anything else.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub auth_required: Option<bool>,
    /// The relay asks for a payment.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub payment_required: Option<bool>,
    /// The relay takes events only on some condition.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub restricted_writes: Option<bool>,
    /// How far in the past a `created_at` may be, in seconds.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub created_at_lower_limit: Option<u64>,
    /// How far in the future a `created_at` may be, in seconds.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub created_at_upper_limit: Option<u64>,
}

// docs/spec/census.md#nip11-rules.
/// What the relay says it keeps of some kinds, with the keys that it states and no other. A null `time` or `count` is
/// stated so: no limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetentionEntry {
    /// The kinds that the entry is about; absent for every other kind.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Vec<KindRange>")]
    pub kinds: Option<Vec<KindRange>>,
    /// Seconds.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<u64>")]
    pub time: Option<Option<u64>>,
    /// The most events that the relay keeps for the kinds; null for no limit.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<u64>")]
    pub count: Option<Option<u64>>,
}

/// A kind, or a closed range of kinds `[from, to]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum KindRange {
    One(u16),
    Range([u16; 2]),
}

/// The most kinds or ranges of kinds that `without_tags` names.
const NAMED: usize = 8;

/// Why a filter by a tag can miss stored events: the words of every text for `untagged_kinds` (docs/spec/statistics.md
/// #untagged). `None` with no kind.
pub fn without_tags(kinds: &[KindRange]) -> Option<String> {
    let of = match kinds {
        [] => return None,
        [KindRange::One(_)] => "kind",
        _ => "kinds",
    };
    let named = kinds.iter().take(NAMED).map(|kind| match kind {
        KindRange::One(kind) => kind.to_string(),
        KindRange::Range([from, to]) => format!("{from}-{to}"),
    });
    let mut named = named.collect::<Vec<_>>().join(", ");
    if let Some(more) = kinds.len().checked_sub(NAMED).filter(|n| *n > 0) {
        named.push_str(&format!(" and {more} more"));
    }
    Some(format!(
        "stored events of {of} {named} can be without their tags, so a filter by a tag can miss them"
    ))
}

/// One TLS handshake with SNI and chain verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SslCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The result of the verification; null when the handshake gave none.
    pub verify: Option<String>,
    /// Null, as `issuer`, while the certificate is not stored.
    pub not_after_ms: Option<i64>,
    /// The organisation of the issuer, else its common name.
    pub issuer: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DnsCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The IPv4 addresses of the host.
    #[schemars(title = "IPv4 addresses")]
    pub a: Vec<String>,
    /// The IPv6 addresses of the host.
    #[schemars(title = "IPv6 addresses")]
    pub aaaa: Vec<String>,
}

/// The status and `Server` header of the upgrade response of `open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HttpCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The status of the HTTP answer; null with no answer.
    #[schemars(title = "HTTP status")]
    pub http_status: Option<u16>,
    /// The `Server` header of the answer; null with none.
    pub server: Option<String>,
}

/// The address that `open` used in the user's ASN database (`asn_database`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    pub ip: Option<String>,
    /// The number of the autonomous system of the address; null when it is not known.
    pub asn: Option<u32>,
    /// The AS organisation.
    pub as_org: Option<String>,
    /// The announced prefix, CIDR.
    pub prefix: Option<String>,
    // docs/spec/census.md#geo.
    /// The address is in the CDN ranges: the ASN and the prefix are those of the edge network, not of the relay's host.
    /// Null, as every fact of the database, while they are not stored.
    pub edge: Option<bool>,
}

/// The address that `open` used in the user's geo database (`geo_database`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GeoCheck {
    pub at_ms: i64,
    pub status: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    pub ip: Option<String>,
    /// ISO 3166 alpha-2; null when not measured and for an address in the CDN ranges.
    pub country: Option<String>,
    /// The provider when the address is in the CDN ranges: the place is that of the edge ("behind CDN <provider>").
    pub cdn: Option<String>,
}

/// The medians of the census checks of the window, from this installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Latency {
    pub last: String,
    /// The checks that the medians are of.
    pub checks: u64,
    pub open_p50_ms: Option<u64>,
    pub read_p50_ms: Option<u64>,
    pub vantage: Vantage,
}

// docs/spec/census.md#canary.
/// Where the values are measured from, from the latest `rounds` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Vantage {
    /// The address families whose canary passed.
    pub families: Vec<String>,
    /// The place of this installation as a geohash; null when it is not set.
    pub geohash: Option<String>,
    /// The number of the autonomous system that this installation connects from; null when it is not known.
    pub asn: Option<u32>,
}

/// One closed UTC day of `relay_health_day`; the outcomes add up to `rounds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthDay {
    /// `YYYY-MM-DD`.
    pub day: String,
    /// The census rounds of the day.
    pub rounds: u32,
    /// The rounds in which the relay answered.
    pub answered: u32,
    /// The rounds in which the relay answered that this installation asks too much.
    pub limited: u32,
    /// The rounds in which the relay could not be reached from this installation.
    pub failed: u32,
    /// The rounds in which the relay refused this installation.
    pub refused: u32,
    /// The rounds that say nothing of the relay: this installation had no network itself.
    pub unknown: u32,
    pub open_p50_ms: Option<u64>,
    pub read_p50_ms: Option<u64>,
}

/// Census rounds over the window by outcome: counts, never an uptime percentage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenSuccess {
    pub last: String,
    /// The rounds in which the relay was asked.
    pub attempted: u64,
    /// The rounds in which the relay answered.
    pub ok: u64,
    /// The rounds in which the relay answered that this installation asks too much.
    pub limited: u64,
    /// The rounds in which the relay refused this installation.
    pub refused: u64,
    /// The rounds that say nothing of the relay: this installation had no network itself.
    pub unknown: u64,
}

/// What the record has of the relay: the statistics tables and, for `history`, the sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Collection {
    /// The events of the last 30 days that this installation saw on the relay; null, as `days`, without provenance and
    /// before the first closed insert day.
    #[schemars(title = "Seen 30d")]
    pub events_30d: Option<u64>,
    /// The events seen on this relay and on no other in the last complete month; null also for a relay with no event of
    /// the month.
    #[schemars(title = "On no other")]
    pub seen_on_no_other: Option<SeenOnNoOther>,
    /// The events that the relay dropped in the last complete month, and the ids that were audited in it; null when they
    /// are not counted.
    pub removals: Option<Removals>,
    /// The events of the last complete month that came from the relay first; null also for a relay that delivered none
    /// live.
    pub arrived_first: Option<ArrivedFirst>,
    /// Null for a relay that was never asked, while collect has said nothing of it.
    pub history: Option<History>,
    /// New (event, relay) pairs per `created_at` day, the 30 days up to `complete_to`; a day with none is absent.
    pub days: Option<Vec<DayEvents>>,
    /// The last of the 30 days of `events_30d` and `days`; null when they are.
    pub complete_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DayEvents {
    /// A UTC day, `YYYY-MM-DD`.
    pub day: String,
    pub events: u64,
}

/// The paths of the documents beside this one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayLinks {
    /// The path of this document.
    #[schemars(title = "This document")]
    #[serde(rename = "self")]
    pub self_: String,
    /// The path of the checks of the relay.
    pub checks: String,
    /// The path of the versions of its information document.
    pub nip11: String,
    /// The path of the sessions with the relay.
    pub sessions: String,
}

/// A page of the sessions of one relay, by time descending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionsDoc {
    pub format: SessionsFormat,
    pub relay: String,
    pub items: Vec<SessionItem>,
    pub next: Option<String>,
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

// docs/spec/data.md#sessions.
/// One `sessions` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionItem {
    /// The number of the session.
    #[schemars(title = "Session")]
    pub id: u64,
    pub method: Method,
    pub access: Access,
    pub t_from: u64,
    pub t_to: u64,
    pub started_ms: i64,
    /// Null while the session is open.
    pub ended_ms: Option<i64>,
    /// The events or the ids that the relay gave in the session.
    pub found: u64,
    /// Ids the relay announced and did not serve.
    pub missing: u64,
    pub status: Status,
}

/// A page of the checks of one relay, by time descending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChecksDoc {
    pub format: ChecksFormat,
    pub relay: String,
    pub items: Vec<CheckItem>,
    pub next: Option<String>,
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

/// A page of the versions of the NIP-11 document of one relay, over all its addresses, the one it gave last first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11VersionsDoc {
    pub format: Nip11Format,
    pub relay: String,
    pub items: Vec<Nip11Version>,
    pub next: Option<String>,
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11Version {
    /// SHA-256 of the body.
    pub sha256: String,
    /// When the relay gave this version first, in Unix milliseconds.
    pub first_fetched_ms: i64,
    /// When the relay gave this version last, in Unix milliseconds.
    pub last_fetched_ms: i64,
}

/// One version of the NIP-11 document of one relay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11VersionDoc {
    pub format: Nip11DocFormat,
    pub relay: String,
    /// The SHA-256 of the document as the relay gave it, lower-case hex.
    pub sha256: String,
    /// The last time that the relay gave it.
    pub fetched_ms: i64,
    /// The parsed body; null when it is not valid JSON.
    pub document: Option<serde_json::Value>,
    /// The body when it is not valid JSON, each byte that is no UTF-8 as U+FFFD; else null.
    pub raw: Option<String>,
    pub links: Links,
}

/// One check. The fields of one check type have the names of its entry in `latest` and are null on a row of another
/// type; `ip` is the address of `open`, `net` and `geo`, `cdn` the provider of `open` and `geo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckItem {
    #[serde(rename = "type")]
    pub kind: CheckType,
    /// The number of the census round.
    pub round: u32,
    pub status: CheckStatus,
    /// The word for what went wrong; absent after an `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// The time that the check took, in milliseconds; null when it did not reach its end.
    pub ms: Option<u64>,
    /// `open`: `v4` or `v6`, the family of the address used; null when it reached no address.
    pub family: Option<String>,
    pub ip: Option<String>,
    /// `open`, `geo`: the provider when the address is in the CDN ranges.
    pub cdn: Option<String>,
    /// `open`: a phase not reached is null, never 0.
    pub phases_ms: Option<Phases>,
    /// `read`: the events that the relay sent before the end of the stored ones.
    pub events: Option<u32>,
    /// `write`, `stored`, `retained`: the id of the probe event, lower-case hex.
    pub probe_event: Option<String>,
    /// `retained`: the age of the probe event that was asked for, in seconds.
    pub probe_age_s: Option<u32>,
    /// `nip11`: the software that the relay names.
    pub software: Option<String>,
    /// `nip11`: the version of the software that the relay names.
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    pub limitation: Option<Limitation>,
    /// `nip11`: what the relay says it keeps, by kind.
    pub retention: Option<Vec<RetentionEntry>>,
    /// `nip11`: the rules that the information document breaks.
    pub conformance_errors: Option<Vec<String>>,
    /// `nip11`: the version of the rules that judged the document.
    pub rule_version: Option<u32>,
    /// `http`: the status of the answer.
    pub http_status: Option<u16>,
    /// `http`: the `Server` header of the answer.
    pub server: Option<String>,
    /// `dns`: the IPv4 addresses of the host, sorted.
    pub a: Option<Vec<String>>,
    /// `dns`: the IPv6 addresses of the host.
    #[schemars(title = "IPv6 addresses")]
    pub aaaa: Option<Vec<String>>,
    /// `ssl`: the result of the verification; null when the handshake gave none.
    pub verify: Option<String>,
    /// `ssl`: the end of the certificate, in Unix milliseconds.
    #[schemars(title = "Certificate ends")]
    pub not_after_ms: Option<i64>,
    /// `ssl`: who signed the certificate.
    pub issuer: Option<String>,
    /// `net`: the number of the autonomous system of the address.
    pub asn: Option<u32>,
    /// `net`: the organisation that runs the autonomous system of the address.
    #[schemars(title = "Network operator")]
    pub as_org: Option<String>,
    /// `net`: the announced address range of the address.
    pub prefix: Option<String>,
    /// `net`: the address is in the ranges of a CDN, so the values are those of its edge.
    pub edge: Option<bool>,
    /// `geo`: the country of the address, ISO 3166 alpha-2.
    pub country: Option<String>,
    /// When the check was made, in Unix milliseconds.
    #[schemars(title = "Time")]
    pub at_ms: i64,
}

// docs/spec/census.md#checks.
/// What a check measures. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckType {
    Open,
    Read,
    Write,
    Stored,
    Retained,
    Nip11,
    Http,
    Dns,
    Ssl,
    Net,
    Geo,
}
