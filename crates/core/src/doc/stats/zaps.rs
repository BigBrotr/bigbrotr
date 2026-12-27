//! `bigbrotr.stats.zaps/1`: the amounts that zap receipts state, per month, and per receiver, zapped event or stated
//! sender when a request names one (`zap_month`, `zap_signer_month`, docs/spec/statistics.md#zap-month). A receipt is a
//! claim of its publisher: `verified` is `false` in every answer.

use std::ops::Deref;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{AnalyticsError, Items, NoParams, PageItem, ZapsMeaning};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, Missing, MissingWord, StatsPage};

format_word!(ZapsFormat, "bigbrotr.stats.zaps/1");

costed!(ZapsDoc: 0.page.cost);

/// A page of receipt amounts, as given; `ZapsDoc::try_from` checks each median against its receipts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ZapsDocFields {
    pub format: ZapsFormat,
    pub meaning: ZapsMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    /// The share of the receipts of the whole period, whatever the target, that the 10 largest signers signed; null
    /// when no receipt of the period counts.
    pub top10_signer_share: Option<f64>,
    /// Always false: no receipt proves a payment.
    pub verified: Unverified,
    /// Null with its word in `missing` when kind 9735 is stored at `skip` (`not_collected`) or `meta`
    /// (`not_measured`) now.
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
        let items = || f.items.iter().flat_map(|items| items.iter());
        let is_of_months = items().next().is_some_and(Zaps::is_of_month);
        for item in items() {
            let rule = if item.is_of_month() != is_of_months {
                "every item is of a target or a type, or none is"
            } else if let Some(rule) = item.broken() {
                rule
            } else {
                continue;
            };
            let target = item.target.as_deref().unwrap_or("every receipt");
            return Err(AnalyticsError {
                row: format!("{} {target}", item.month),
                rule,
            });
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

impl ZapTarget {
    /// The name of the tag that a receipt has it in.
    pub fn word(self) -> &'static str {
        match self {
            ZapTarget::Receiver => "p",
            ZapTarget::Event => "e",
            ZapTarget::Sender => "P",
        }
    }
}

/// The numbers of an item: a month that has none of them names each in `missing`.
const NUMBERS: [&str; 8] = [
    "receipts",
    "msat",
    "p50_msat",
    "invalid",
    "repeated",
    "implausible",
    "self",
    "receiver_signed",
];

/// The receipts of one month, or those of the month that name one target. Only `receipts`, `msat` and `p50_msat` count
/// amounts; the other classes are apart and in no sum. A receipt names a receiver, and often an event and a sender, so the
/// items of two target types count it twice. A month that has receipts stored without their tags, and no other one that
/// the answer asks for, is one item with no number, never a 0 and never left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Zaps {
    /// `YYYY-MM` of `created_at` of the receipt.
    pub month: String,
    /// Null when the item is of every receipt of the month. In an item with no number: the type that was asked.
    pub target_type: Option<ZapTarget>,
    /// Hex, lower case; null when the item is of every receipt of the month. In an item with no number: the target that
    /// was asked.
    pub target: Option<String>,
    /// The receipts whose amount is counted. This number and those after it are null, with `not_measured` in `missing`,
    /// when each receipt that could be one of them is `unknown`.
    pub receipts: Option<u64>,
    /// The sum of the amounts that the receipts state, in millisatoshi.
    #[schemars(title = "Stated amount")]
    pub msat: Option<u64>,
    /// The nearest-rank median of the same amounts; null when no receipt counts.
    pub p50_msat: Option<u64>,
    /// No valid amount, or a request that does not match the receipt.
    pub invalid: Option<u64>,
    /// An invoice counted before.
    pub repeated: Option<u64>,
    /// An invoice above 1,000,000 sats.
    pub implausible: Option<u64>,
    /// The stated sender is the receiver.
    #[serde(rename = "self")]
    pub own: Option<ZapClass>,
    /// The receiver signed the receipt.
    pub receiver_signed: Option<ZapClass>,
    /// The receipts of the month that are stored without their tags: whom they name and what they state is not known, and
    /// they are in no other number.
    pub unknown: u64,
    /// Each number of an item that has none; empty in every other item.
    pub missing: Missing,
}

impl Zaps {
    /// The item of a month whose receipts are all `unknown` ones, for the type and the target that were asked.
    pub fn not_measured(
        month: String,
        (target_type, target): (Option<ZapTarget>, Option<String>),
        unknown: u64,
    ) -> Zaps {
        Zaps {
            month,
            target_type,
            target,
            receipts: None,
            msat: None,
            p50_msat: None,
            invalid: None,
            repeated: None,
            implausible: None,
            own: None,
            receiver_signed: None,
            unknown,
            missing: Zaps::missing(),
        }
    }

    fn missing() -> Missing {
        let word = |number: &str| (number.to_owned(), MissingWord::NotMeasured);
        Missing(NUMBERS.map(word).into())
    }

    /// Whether the item is of every receipt of its month.
    fn is_of_month(&self) -> bool {
        self.target_type.is_none() && self.target.is_none()
    }

    /// The rule that the item breaks.
    fn broken(&self) -> Option<&'static str> {
        let others = [
            self.msat,
            self.invalid,
            self.repeated,
            self.implausible,
            self.own.map(|c| c.count),
            self.receiver_signed.map(|c| c.count),
        ];
        let Some(receipts) = self.receipts else {
            let has_none = self.p50_msat.is_none() && others.iter().all(Option::is_none);
            let is_told = |number: &&str| {
                let mut told = self.missing.0.iter();
                told.any(|(path, word)| path == *number && *word == MissingWord::NotMeasured)
            };
            let names_each = self.missing.0.len() == NUMBERS.len() && NUMBERS.iter().all(is_told);
            let rule = "a month with no number has unknown receipts, and names each number";
            return (!has_none || !names_each || self.unknown == 0).then_some(rule);
        };
        let has_its_median = match self.p50_msat {
            None => receipts == 0 && self.msat == Some(0),
            Some(median) => receipts > 0 && Some(median) <= self.msat,
        };
        if others.contains(&None) || !self.missing.0.is_empty() {
            Some("an item with receipts has each number, and misses none")
        } else if !has_its_median {
            Some("p50_msat is null when no receipt counts, and at most msat otherwise")
        } else if self.target.is_none() != self.target_type.is_none() {
            Some("an item with numbers has a target and its type, or neither")
        } else {
            None
        }
    }
}

impl PageItem for Zaps {
    type Key = (Option<ZapTarget>, Option<String>);

    fn key(&self) -> (&str, Option<Self::Key>) {
        let of = (self.target_type, self.target.clone());
        (&self.month, self.receipts.is_some().then_some(of))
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
