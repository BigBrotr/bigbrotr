//! `bigbrotr.stats.zaps/1`: the amounts that zap receipts state, per month and receiver, zapped event or stated sender
//! (`zap_month`, `zap_signer_month`, docs/spec/statistics.md#zap-month). A receipt is a claim of its publisher:
//! `verified` is `false` in every answer.

use std::ops::Deref;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{AnalyticsError, Items, NoParams, PageItem, ZapsMeaning};
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

format_word!(ZapsFormat, "bigbrotr.stats.zaps/1");

/// A page of receipt amounts, as given; `ZapsDoc::try_from` checks each median against its receipts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ZapsDocFields {
    pub format: ZapsFormat,
    pub meaning: ZapsMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    /// The share of the receipts of the whole period that the 10 largest signers signed, whatever the target; null
    /// when the period has no receipt.
    pub top10_signer_share: Option<f64>,
    /// Always false: no receipt proves a payment.
    pub verified: Unverified,
    /// Null with its word in `missing` when kind 9735 is stored at `skip` (`not_collected`) or `meta`
    /// (`not_measured`).
    pub items: Option<Items<Zaps>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// A page of receipt amounts in which a sum has its median: null only when no receipt counts, never 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "ZapsDocFields", into = "ZapsDocFields")]
pub struct ZapsDoc(ZapsDocFields);

impl Deref for ZapsDoc {
    type Target = ZapsDocFields;

    fn deref(&self) -> &ZapsDocFields {
        &self.0
    }
}

impl From<ZapsDoc> for ZapsDocFields {
    fn from(d: ZapsDoc) -> ZapsDocFields {
        d.0
    }
}

impl TryFrom<ZapsDocFields> for ZapsDoc {
    type Error = AnalyticsError;

    fn try_from(f: ZapsDocFields) -> Result<ZapsDoc, AnalyticsError> {
        for item in f.items.iter().flat_map(|items| items.iter()) {
            let fits = match item.p50_msat {
                None => item.receipts == 0 && item.msat == 0,
                Some(median) => item.receipts > 0 && median <= item.msat,
            };
            if !fits {
                return Err(AnalyticsError {
                    row: format!("{} {}", item.month, item.target),
                    rule: "p50_msat is null when no receipt counts, and at most msat otherwise",
                });
            }
        }
        Ok(ZapsDoc(f))
    }
}

/// The value of `verified`: `false`, and no other value reads as it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unverified;

impl Serialize for Unverified {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(false)
    }
}

impl<'de> Deserialize<'de> for Unverified {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Unverified, D::Error> {
        if bool::deserialize(deserializer)? {
            return Err(serde::de::Error::custom("no zap receipt is verified"));
        }
        Ok(Unverified)
    }
}

impl JsonSchema for Unverified {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Unverified".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "boolean", "const": false })
    }
}

/// What `target` is. A closed list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum ZapTarget {
    /// The receiver.
    #[serde(rename = "p")]
    Receiver,
    /// The zapped event.
    #[serde(rename = "e")]
    Event,
    /// The stated sender.
    #[serde(rename = "P")]
    Sender,
}

/// The receipts of one month for one target. Only `receipts`, `msat` and `p50_msat` count amounts; the other
/// classes are apart and in no sum.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Zaps {
    /// `YYYY-MM` of `created_at` of the receipt.
    pub month: String,
    pub target_type: ZapTarget,
    /// Hex, lower case.
    pub target: String,
    /// The receipts whose amount is counted.
    pub receipts: u64,
    /// The sum of the amounts that the receipts state, in millisatoshi.
    #[schemars(title = "Stated amount")]
    pub msat: u64,
    /// The nearest-rank median of the same amounts; null when no receipt counts.
    pub p50_msat: Option<u64>,
    /// No valid amount, or a request that does not match the receipt.
    pub invalid: u64,
    /// An invoice counted before.
    pub repeated: u64,
    /// An invoice above 1,000,000 sats.
    pub implausible: u64,
    /// The stated sender is the receiver.
    #[serde(rename = "self")]
    pub own: ZapClass,
    /// The receiver signed the receipt.
    pub receiver_signed: ZapClass,
}

impl PageItem for Zaps {
    type Key = (ZapTarget, String);

    fn key(&self) -> (&str, Option<(ZapTarget, String)>) {
        (&self.month, Some((self.target_type, self.target.clone())))
    }
}

/// A class of receipts counted apart, with no median.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ZapClass {
    /// The receipts of the class.
    pub count: u64,
    /// The sum of the amounts that the receipts state, in millisatoshi.
    #[schemars(title = "Stated amount")]
    pub msat: u64,
}
