//! The relay documents (docs/spec/api.md#res-relays, docs/spec/api.md#res-relay): the relay list with the registry
//! counts, one relay, and the pages of its sessions and its checks. A field whose source comes in a later stage is
//! `null` until then; the census defines the check fields (docs/spec/census.md#reading).

use std::fmt;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CheckStatus, GoneByCause, Health, Missing, Network, RelayState, present};
use crate::num::float;
use crate::relay_state::{CheckReason, Words};
use crate::session::Status;
use crate::{Access, Class, Method};

format_word!(RelaysFormat, "bigbrotr.relays/1");
format_word!(RelayFormat, "bigbrotr.relay/1");
format_word!(SessionsFormat, "bigbrotr.sessions/1");
format_word!(ChecksFormat, "bigbrotr.checks/1");
format_word!(RelayCountsFormat, "bigbrotr.relay_counts/1");
format_word!(Nip11Format, "bigbrotr.nip11/1");
format_word!(Nip11DocFormat, "bigbrotr.nip11_doc/1");

/// A page of the relays that match a filter, with the registry totals whatever the filter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelaysDoc {
    pub format: RelaysFormat,
    /// The exact number of relays that match the filter.
    pub matching: u64,
    pub counts: RegistryCounts,
    pub items: Vec<RelayItem>,
    pub next: Option<String>,
    pub plan: String,
    pub as_of_ms: i64,
}

/// The registry totals; a relay is a URL, so the distinct addresses stand beside every relay count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegistryCounts {
    pub collected: u64,
    pub known: u64,
    /// Collected relays whose run of refused rounds is shorter than 7 days.
    pub paused: u64,
    /// Collected relays whose run is 7 days or more.
    pub refusing: u64,
    /// Rows of the candidate queue.
    pub candidates: u64,
    pub aliases: u64,
    pub addresses: AddressCounts,
}

/// The distinct addresses that the latest `open` of the relays connected to; those in the CDN ranges apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddressCounts {
    pub collected: u64,
    pub collected_cdn: u64,
    pub known: u64,
    pub known_cdn: u64,
}

/// Which relays a list or a count holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelayScope {
    /// The relays with `collected` true.
    #[default]
    Collected,
    /// Every relay of the registry.
    Known,
}

/// The field whose values `bigbrotr.relay_counts/1` counts the relays by.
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
pub struct RelayCountsDoc {
    pub format: RelayCountsFormat,
    pub by: RelaysBy,
    pub scope: RelayScope,
    pub items: Vec<RelayCount>,
    /// The relays that match the filter: the sum of the items.
    pub total: u64,
    /// The distinct addresses of all of them outside the CDN ranges: an address that two values share counts once here.
    pub addresses: u64,
    pub addresses_cdn: u64,
    /// The relays of each scope, whatever the filter.
    pub scopes: ScopeCounts,
    pub as_of_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayCount {
    /// Null for the relays without a value.
    pub value: Option<String>,
    pub relays: u64,
    pub addresses: u64,
    pub addresses_cdn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScopeCounts {
    pub collected: u64,
    pub known: u64,
}

/// One relay of the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayItem {
    pub url: String,
    pub network: Network,
    pub state: RelayState,
    /// The reason of the latest state change (`validated`, `down-7d`, `refused-30d`, …).
    pub state_reason: String,
    pub health: Health,
    /// Since when `health` is `down`; null for any other health.
    pub down_since_ms: Option<i64>,
    /// Collect reads the relay now.
    pub collected: bool,
    /// Null for a relay that is not collected and that collect has no status of.
    pub live: Option<LiveSocket>,
    /// Null before the probe.
    pub class: Option<Class>,
    /// From NIP-11: null before v0.5.
    pub software: Option<String>,
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    /// The NIPs whose behaviour this installation saw.
    pub tested_nips: Vec<u16>,
    /// The median `ms` of the `ok` census `open` checks of the last 24 h.
    pub open_p50_ms: Option<u64>,
    pub last_check_ms: Option<i64>,
    /// The reason of the latest check that ran when it is `fail` or `unknown`.
    pub last_check_reason: Option<String>,
    /// ISO 3166 of the latest `geo` check: null before v0.5, when not measured and in the CDN ranges.
    pub country: Option<String>,
    pub cdn: Option<String>,
    /// Seen by this installation in the last 30 days (v0.4).
    pub events_30d: Option<u64>,
    /// v0.4.
    pub seen_on_no_other: Option<SeenOnNoOther>,
    /// v0.5.
    pub removals: Option<Removals>,
    /// Null for a relay that is not collected or was never asked.
    pub history: Option<History>,
    /// v0.10.
    pub reach: Option<Reach>,
    pub missing: Missing,
    /// Null for a relay with a secret path, for every caller but an `ops` token (docs/spec/api.md#access).
    pub links: Option<SelfLink>,
}

/// The socket of collect at a relay, from the status that collect writes every 10 s (docs/spec/collect.md#backoff).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveSocket {
    /// `probe` (also before collect wrote a status), `connected`, `backoff` (it waits after a failure), `refused` (its
    /// host is paused) or `revisit` (no live socket: a visit a day).
    pub socket: String,
    /// Failed attempts in a row.
    pub attempts: u32,
    /// The end of the wait: of the backoff, or of the pause of a refused host. Null when no attempt waits.
    pub next_attempt_ms: Option<i64>,
    /// The reason word of the last failure or refusal (`dns`, `tls`, `http`, `rate-limited`, …).
    pub last_error: Option<String>,
    /// The first refused round of the current run of refusals; null outside a run.
    pub refused_since_ms: Option<i64>,
}

/// The events of the last complete month seen on this relay and on no other collected relay, with the coverage of
/// the month (docs/spec/api.md#denominators).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SeenOnNoOther {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    pub events: u64,
    pub share: f64,
    /// Whether the author declares this relay as a write relay at `created_at`.
    pub declared: YesNoUnknown,
    /// Null, as the three fields after it, for a month that has no denominators: history does not ask for it
    /// (docs/spec/api.md#denominators).
    pub relays_covered: Option<u64>,
    pub relays_collected: Option<u64>,
    /// Null also when the collected relays have no events in the 3 months before (docs/spec/statistics.md#coverage).
    pub weighted_share: Option<f64>,
    pub low_coverage: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct YesNoUnknown {
    pub yes: u64,
    pub no: u64,
    pub unknown: u64,
}

/// The removals of a relay in one month as given; `Removals::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RemovalFields {
    /// `YYYY-MM` of the audit.
    pub month: String,
    pub retention: u64,
    pub superseded: u64,
    pub deleted: u64,
    pub expired: u64,
    pub unexplained: u64,
    /// The `back` transitions.
    pub back: u64,
    /// The ids that the audit compared on the relay in that month, one pass per window.
    pub audited: u64,
    /// `unexplained / audited`, the only share; null with `audited` 0, which the surfaces print "not audited".
    pub unexplained_share: Option<f64>,
}

/// The copies that the relay stopped serving in a month, by removal cause, with the `back` transitions and the ids
/// audited (`relay_removal_month`, docs/spec/statistics.md#relay-removal-month): one object in `relays/1`, `relay/1`
/// and `stats.relay/1`. [`Removals::new`] computes the share. A document read keeps the share it holds (the examples
/// of docs/spec/api.md print it rounded); a share with `audited` 0, or none with `audited` above 0, is never built and
/// never read.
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
    /// The oldest `created_at` that a closed session covered; null with none.
    pub t_from: Option<u64>,
    /// The part of the window from `[collect] since` to now that closed sessions covered; null when `since` asks for no
    /// history.
    pub covered_share: Option<f64>,
    /// The status of the latest closed history session.
    pub last_status: Status,
}

/// The relay's item of `/v1/stats/relay-reach` with the default read parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reach {
    /// The reachable seconds over the measured ones.
    pub reachable_share: f64,
    pub measured_s: u64,
    pub unknown_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfLink {
    #[serde(rename = "self")]
    pub self_: String,
}

/// One relay: what the census measured and what collect does with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayDoc {
    pub format: RelayFormat,
    pub url: String,
    /// The number of the relay in the registry, which logs and notifications print; never used again for another URL.
    pub relay_id: u32,
    pub network: Network,
    pub state: RelayState,
    pub state_reason: String,
    pub health: Health,
    pub collected: bool,
    pub class: Option<Class>,
    /// The addresses that the relay map counts under this relay.
    pub aliases: Vec<String>,
    /// The URL that differs only in the scheme, when it is a relay of the registry that is not an alias.
    pub twin: Option<String>,
    /// The target that the registry keeps for this alias (`alias_of`, docs/spec/census.md#alias-row); null unless
    /// `state` is `alias`.
    pub alias_of: Option<String>,
    pub discovered: Discovered,
    pub refused: Refused,
    pub limited: Limited,
    /// Null for a relay with no `open` + `read` rounds: an alias, a blocked relay, a relay outside `[collect] relays`
    /// (docs/spec/census.md#scope). A `down` relay that collect reads keeps it, so the stale rule of
    /// docs/spec/api.md#conventions has its interval: both intervals are the larger of 900 and the nominal wait after
    /// the relay's last failed connection, `retry::failure` of the failures of that run and the time from the first of
    /// them to the last, with no spread (docs/spec/collect.md#backoff). The run is the failed connections of both
    /// roles in a row, with no answered round between them. An answered reconnect does not change it: the value of the
    /// run that just ended holds while the relay is `down`, until the census judges that round. `stretched` is false:
    /// the ladder has no stretch.
    pub pace: Option<Pace>,
    /// Null for a relay that is not collected.
    pub live: Option<Live>,
    pub received: Received,
    pub alerts: Vec<RelayAlert>,
    pub latest: Latest,
    pub tested_nips: Vec<u16>,
    pub latency: Latency,
    /// The last 30 closed UTC days; null before v0.5.
    pub health_days: Option<Vec<HealthDay>>,
    pub open_success: OpenSuccess,
    /// Null for a relay that is not collected, and before v0.4.
    pub collection: Option<Collection>,
    pub missing: Missing,
    pub links: RelayLinks,
    pub as_of_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Discovered {
    pub at_ms: i64,
    pub source: String,
}

/// The refusals of the relay in 7 days and the pause in force (docs/spec/census.md#refused).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Refused {
    pub last: String,
    pub count: u64,
    pub last_ms: Option<i64>,
    pub paused_until_ms: Option<i64>,
    /// The first refused round of the current run; null when the last round was not refused.
    pub since_ms: Option<i64>,
    /// Null with no run.
    pub words: Option<Words>,
    /// The last refused answer with its kept headers.
    pub answer: Option<RefusedAnswer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefusedAnswer {
    /// Null for a refusal that is no HTTP answer (`CLOSED rate-limited:`, a rate `NOTICE`).
    pub http_status: Option<u16>,
    pub retry_after: Option<String>,
    pub server: Option<String>,
    pub cf_mitigated: Option<String>,
    pub via: Option<String>,
}

/// The `limited` rounds of the relay in the window as given; `Limited::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LimitedRounds {
    pub last: String,
    /// The rounds whose outcome is `limited` (docs/spec/census.md#health-evidence).
    pub count: u64,
    /// The answer of the last of them; null with `count` 0.
    pub answer: Option<LimitedAnswer>,
}

/// The `limited` rounds of the relay in 24 h, with the answer of the last one: the facts of the `limited` line of
/// docs/spec/census.md#reading. A count with no answer, or an answer with no count, is never built and never read.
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

/// What the new connection of a `limited` round got, as its `checks` row keeps it (docs/spec/census.md#check-result).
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
    /// The interval of the `open` + `read` check of this relay.
    pub interval_s: u32,
    /// The interval that docs/spec/census.md#cadence gives the relay before the host ceiling: 1800 for an `active`
    /// relay that is up or flaky, the step of the retry ladder for a `down` one, 86400 for a `dormant` relay and for
    /// an `active` one that refuses with HTTP 403 for 7 days.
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

/// The interval of the `open` + `read` check of this relay and the host facts that set it: the facts of the `pace`
/// line of docs/spec/census.md#reading (docs/spec/census.md#pace, step 2). `stretched` is true exactly when the
/// interval is longer than the base one; a pace that says otherwise is never built and never read.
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
    pub sockets: Sockets,
    /// The open live session; null when none is open.
    pub session: Option<u64>,
    pub since_ms: Option<i64>,
}

/// The live and history subscriptions open to the relay, at most one of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sockets {
    pub live: u8,
    pub history: u8,
}

/// The copies the relay sent, from its closed sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Received {
    /// `found` of its `live` and `req` sessions that ended in the last 24 h.
    pub last_24h: u64,
    pub total: u64,
    pub rejected: u64,
    /// `found` of its `neg` sessions: ids listed, never sent, so never copies.
    pub announced: Announced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Announced {
    pub last_24h: u64,
    pub total: u64,
}

/// A firing alert whose subject is this relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayAlert {
    pub name: String,
    pub since_ms: i64,
    pub value: String,
}

/// The latest result of each check type (docs/spec/census.md#reading); null when it never ran (`write` with the probe
/// off, `net` and `geo` without a database). A check that is not `ok` carries its `reason` and `reason_text`, both
/// absent after an `ok` (a write `ok` after AUTH keeps the reason `after-auth`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Latest {
    pub open: Option<OpenCheck>,
    pub read: Option<ReadCheck>,
    pub write: Option<WriteProbe>,
    pub nip11: Option<Nip11Check>,
    pub ssl: Option<SslCheck>,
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
    /// The reason and its text of a check that is not `ok`; absent after an `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    pub ms: Option<u64>,
    /// `v4` or `v6`.
    pub family: Option<String>,
    pub ip: Option<String>,
    /// The provider when the address is in the CDN ranges.
    pub cdn: Option<String>,
    pub phases_ms: Phases,
    /// The TCP outcome of each family.
    pub tcp_v4: Option<String>,
    pub tcp_v6: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Phases {
    pub dns: Option<u64>,
    pub tcp: Option<u64>,
    pub tls: Option<u64>,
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
    pub ms: Option<u64>,
    /// Events before `EOSE` as the `read` row keeps them (`UInt32`): the census also counts a relay that sends more
    /// than the `limit` of 1.
    pub events: Option<u32>,
}

/// The three facts of the write probe (docs/spec/census.md#write-probe), each the latest row of its check type; null
/// when that check has no row yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WriteProbe {
    /// `retained`: the previous probe event of the slot is still served, with its age.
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
    pub probe_slot: Option<ProbeSlot>,
    /// `retained`: the age of the event found; null for the other two.
    pub probe_age_s: Option<u32>,
}

/// The slot of a probe event: `h` is read about 1 h after its write, `d` about 24 h after.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProbeSlot {
    H,
    D,
}

/// The NIP-11 fields as the relay states them, and the conformance errors of the rules (v0.5).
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
    pub software: Option<String>,
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    pub limitation: Option<Limitation>,
    pub retention: Option<Vec<RetentionEntry>>,
    pub conformance_errors: Vec<String>,
    pub rule_version: u32,
}

/// `limitation` of NIP-11 with the keys that the relay states and no other: the fields of
/// docs/spec/census.md#checks that the census extracts; a field with a conformance error is absent, never guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Limitation {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_limit: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_message_length: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_subscriptions: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_event_tags: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub max_content_length: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub min_pow_difficulty: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub auth_required: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub payment_required: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "bool")]
    pub restricted_writes: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub created_at_lower_limit: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u64")]
    pub created_at_upper_limit: Option<u64>,
}

/// One `retention` entry of NIP-11, with the keys the relay states and no other. A stated `null` for `time` or `count`
/// (no limit, valid by docs/spec/census.md#nip11-rules) stays `null`, and an absent key stays absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetentionEntry {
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
    pub a: Vec<String>,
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
    pub http_status: Option<u16>,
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
    pub asn: Option<u32>,
    /// The AS organisation.
    pub as_org: Option<String>,
    /// The announced prefix, CIDR.
    pub prefix: Option<String>,
    /// The address is in the CDN ranges: the ASN and the prefix are those of the edge network, not of the relay's
    /// host (docs/spec/census.md#geo). Null, as every fact of the database, while they are not stored.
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
    pub checks: u64,
    pub open_p50_ms: Option<u64>,
    pub read_p50_ms: Option<u64>,
    pub vantage: Vantage,
}

/// Where the values are measured from, from the latest `rounds` row (docs/spec/census.md#canary).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Vantage {
    /// The address families whose canary passed.
    pub families: Vec<String>,
    /// From v0.5.
    pub geohash: Option<String>,
    pub asn: Option<u32>,
}

/// One closed UTC day of `relay_health_day`; the outcomes add up to `rounds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HealthDay {
    /// `YYYY-MM-DD`.
    pub day: String,
    pub rounds: u32,
    pub answered: u32,
    pub limited: u32,
    pub failed: u32,
    pub refused: u32,
    pub unknown: u32,
    pub open_p50_ms: Option<u64>,
    pub read_p50_ms: Option<u64>,
}

/// Census rounds over the window by outcome: counts, never an uptime percentage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenSuccess {
    pub last: String,
    pub attempted: u64,
    pub ok: u64,
    pub limited: u64,
    pub refused: u64,
    pub unknown: u64,
}

/// What the record has of the relay: the statistics tables and, for `history`, the sessions (v0.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Collection {
    /// Null, as `days`, without provenance and before the first closed insert day.
    pub events_30d: Option<u64>,
    /// Null also for a relay with no event of the month.
    pub seen_on_no_other: Option<SeenOnNoOther>,
    /// v0.5.
    pub removals: Option<Removals>,
    /// Null for a relay that was never asked.
    pub history: Option<History>,
    /// New (event, relay) pairs per `created_at` day, the last 30 days; a day with none is absent.
    pub days: Option<Vec<DayEvents>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DayEvents {
    pub day: String,
    pub events: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayLinks {
    pub checks: String,
    pub nip11: String,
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
    pub as_of_ms: i64,
}

/// One `sessions` row (docs/spec/data.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionItem {
    pub id: u64,
    pub method: Method,
    pub access: Access,
    pub t_from: u64,
    pub t_to: u64,
    pub started_ms: i64,
    /// Null while the session is open.
    pub ended_ms: Option<i64>,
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
    pub as_of_ms: i64,
}

/// A page of the versions of the NIP-11 document of one relay, over all its addresses, the one it gave last first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11VersionsDoc {
    pub format: Nip11Format,
    pub relay: String,
    pub items: Vec<Nip11Version>,
    pub next: Option<String>,
    pub plan: String,
    pub as_of_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11Version {
    /// SHA-256 of the body.
    pub sha256: String,
    pub first_fetched_ms: i64,
    pub last_fetched_ms: i64,
}

/// One version of the NIP-11 document of one relay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Nip11VersionDoc {
    pub format: Nip11DocFormat,
    pub relay: String,
    pub sha256: String,
    /// The last time that the relay gave it.
    pub fetched_ms: i64,
    /// The parsed body; null when it is not valid JSON.
    pub document: Option<serde_json::Value>,
    /// The body when it is not valid JSON, each byte that is no UTF-8 as U+FFFD; else null.
    pub raw: Option<String>,
}

/// One `checks` row. The fields of one check type have the names of its entry in [`Latest`] and are null on a row of
/// another type; `ip` is the address of `open`, `net` and `geo`, `cdn` the provider of `open` and `geo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckItem {
    #[serde(rename = "type")]
    pub kind: CheckType,
    pub round: u32,
    pub status: CheckStatus,
    /// The reason and its text of a check that is not `ok`; absent after an `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub reason_text: Option<String>,
    /// Null when the check did not reach its end.
    pub ms: Option<u64>,
    /// `open`: `v4` or `v6`, the family of the address used; null when it reached no address.
    pub family: Option<String>,
    pub ip: Option<String>,
    /// `open`, `geo`: the provider when the address is in the CDN ranges.
    pub cdn: Option<String>,
    /// `open`: a phase not reached is null, never 0.
    pub phases_ms: Option<Phases>,
    /// `read`: the events before `EOSE` as the row keeps them (`UInt32`): the census also counts a relay that sends
    /// more than the `limit` of 1.
    pub events: Option<u32>,
    /// `write`, `stored`, `retained`: the facts of [`ProbeCheck`].
    pub probe_event: Option<String>,
    pub probe_slot: Option<ProbeSlot>,
    pub probe_age_s: Option<u32>,
    /// `nip11`: the facts of [`Nip11Check`].
    pub software: Option<String>,
    pub version: Option<String>,
    pub declared_nips: Option<Vec<u16>>,
    pub limitation: Option<Limitation>,
    pub retention: Option<Vec<RetentionEntry>>,
    pub conformance_errors: Option<Vec<String>>,
    pub rule_version: Option<u32>,
    /// `http`: the status and `Server` header of the upgrade response.
    pub http_status: Option<u16>,
    pub server: Option<String>,
    /// `dns`: the sorted answers.
    pub a: Option<Vec<String>>,
    pub aaaa: Option<Vec<String>>,
    /// `ssl`: the facts of [`SslCheck`].
    pub verify: Option<String>,
    pub not_after_ms: Option<i64>,
    pub issuer: Option<String>,
    /// `net`: the facts of [`NetCheck`].
    pub asn: Option<u32>,
    pub as_org: Option<String>,
    pub prefix: Option<String>,
    pub edge: Option<bool>,
    /// `geo`: the facts of [`GeoCheck`].
    pub country: Option<String>,
    pub at_ms: i64,
}

/// The check types of docs/spec/census.md#checks.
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
