//! What the checks of a relay say (docs/spec/census.md#check-result), and what its information document states.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::present;

/// What a relay with this word of `Live::no_live` refuses, for a person; `None` for one that a limit keeps out of live, or
/// nothing.
// Not a parser: `no_live` is a word that collect wrote in a column with a CHECK, compared with two constants.
pub fn refuses_live(no_live: Option<&str>) -> Option<&'static str> {
    match no_live? {
        "auth_required" => Some("lets only a known key read"),
        "blocked" => Some("blocked the last live question"),
        _ => None,
    }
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
