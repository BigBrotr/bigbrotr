//! `bigbrotr.stats.relay_census/1`: the relays as a population, per ended UTC day of the census: how many were there, how
//! many answered, and how many have each value of one fact (`relay_census_day`,
//! docs/spec/statistics.md#relay-census-day).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::RelayCensusMeaning;
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

format_word!(RelayCensusFormat, "bigbrotr.stats.relay_census/1");
costed!(RelayCensusDoc: page.cost);

/// A page of the relays per ended day of the census, together or by the values of one fact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayCensusDoc {
    pub format: RelayCensusFormat,
    pub meaning: RelayCensusMeaning,
    pub params: RelayCensusParams,
    pub range: AnswerRange,
    /// The oldest day first, then the value of the most relays. Null with its word in `missing` when none is known: with the
    /// census off, and when the fact is known of no relay of these days, which `[]` never says (`not_tested` for `write`,
    /// else `not_measured`).
    pub items: Option<Vec<RelayCensus>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The read parameters of `relay-census`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayCensusParams {
    /// The fact whose values the relays are counted by.
    pub by: CensusFact,
    pub scope: CensusScope,
}

// The dims of docs/spec/statistics.md#relay-census-day that count relays.
/// A fact of the census. `software`, `version`, `nip_declared`, `requires`, `retention_declared` and `operator` are what
/// the relays state; the others are what this installation measured. An open list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CensusFact {
    /// No fact: every relay of the scope.
    #[default]
    All,
    /// The state at the end of the day.
    State,
    /// The health at the end of the day, of the active relays.
    Health,
    Network,
    /// Where the relay was found.
    Source,
    /// The country of the address that answered; `cdn` for an address of a CDN.
    Country,
    /// The number of the autonomous system of that address.
    Asn,
    /// The CDN of that address.
    Cdn,
    /// Whether the relay can be reached over IPv6: `yes` or `no`.
    Ipv6,
    Software,
    Version,
    /// One value for each NIP that a relay names.
    NipDeclared,
    /// One value for each NIP that a check shows.
    NipTested,
    /// What the relay says that it asks for: `auth`, `payment`, `restricted_writes`, `pow`.
    Requires,
    /// Whether it names how long it keeps events: `yes` or `no`.
    RetentionDeclared,
    /// What a read of the census got.
    Read,
    /// What the write probe got, and whether the event was there afterwards.
    Write,
    TlsVerify,
    TlsIssuer,
    /// The key of the operator, where two relays or more state it; null for the keys of one relay each.
    Operator,
}

impl CensusFact {
    pub const EVERY: [CensusFact; 20] = [
        CensusFact::All,
        CensusFact::State,
        CensusFact::Health,
        CensusFact::Network,
        CensusFact::Source,
        CensusFact::Country,
        CensusFact::Asn,
        CensusFact::Cdn,
        CensusFact::Ipv6,
        CensusFact::Software,
        CensusFact::Version,
        CensusFact::NipDeclared,
        CensusFact::NipTested,
        CensusFact::Requires,
        CensusFact::RetentionDeclared,
        CensusFact::Read,
        CensusFact::Write,
        CensusFact::TlsVerify,
        CensusFact::TlsIssuer,
        CensusFact::Operator,
    ];

    /// The word of the parameter, and the `dim` of the table.
    pub const fn as_str(self) -> &'static str {
        match self {
            CensusFact::All => "all",
            CensusFact::State => "state",
            CensusFact::Health => "health",
            CensusFact::Network => "network",
            CensusFact::Source => "source",
            CensusFact::Country => "country",
            CensusFact::Asn => "asn",
            CensusFact::Cdn => "cdn",
            CensusFact::Ipv6 => "ipv6",
            CensusFact::Software => "software",
            CensusFact::Version => "version",
            CensusFact::NipDeclared => "nip_declared",
            CensusFact::NipTested => "nip_tested",
            CensusFact::Requires => "requires",
            CensusFact::RetentionDeclared => "retention_declared",
            CensusFact::Read => "read",
            CensusFact::Write => "write",
            CensusFact::TlsVerify => "tls_verify",
            CensusFact::TlsIssuer => "tls_issuer",
            CensusFact::Operator => "operator",
        }
    }
}

/// Which relays are counted. A closed list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CensusScope {
    /// Those that answered a round of the day.
    #[default]
    Answered,
    /// Every one that this installation knew at the end of the day.
    Known,
}

impl CensusScope {
    pub const EVERY: [CensusScope; 2] = [CensusScope::Answered, CensusScope::Known];

    pub const fn as_str(self) -> &'static str {
        match self {
            CensusScope::Answered => "answered",
            CensusScope::Known => "known",
        }
    }
}

/// The relays of one day with one value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayCensus {
    /// The ended UTC day, `YYYY-MM-DD`.
    pub day: String,
    /// The value of the fact, 64 characters at most. Null with `by=all`, and with `by=operator` for the keys that one
    /// relay each states.
    pub value: Option<String>,
    pub relays: u64,
    /// The relays of the scope of which the fact is known. The items of a day do not add up to it: a relay can have several
    /// values, or none.
    pub counted: u64,
    /// `relays / counted`; null for a day with no such relay.
    pub share: Option<f64>,
    /// The distinct addresses of these relays outside the CDN ranges.
    pub addresses: u64,
    /// Those inside them.
    pub addresses_cdn: u64,
}
