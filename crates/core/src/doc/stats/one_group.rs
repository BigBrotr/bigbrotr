//! `bigbrotr.stats.one_group/1`: the events of each month whose every holder has one host, network, address, AS, country,
//! stated operator or stated software in common (`holder_month`, docs/spec/statistics.md#holder-month). It says where the
//! copies that this installation saw are, never that another relay has none.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Items, MonthCoverage, MonthRow, NotRecorded, OneGroupMeaning, PageItem};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

format_word!(OneGroupFormat, "bigbrotr.stats.one_group/1");
costed!(OneGroupDoc: page.cost);

/// A page of the events that are on the relays of one group only, per month and per what the relays have in common, or per
/// group of one such property.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OneGroupDoc {
    pub format: OneGroupFormat,
    pub meaning: OneGroupMeaning,
    pub params: OneGroupParams,
    pub range: AnswerRange,
    /// The oldest month first; then by property, or the group with the most events first. Null with its word in `missing`
    /// when none is known: `not_measured` with `by` when the census knew the property of no relay.
    pub items: Option<Items<OneGroupItem>>,
    /// One item per month of the answer, kind-less.
    pub coverage: Vec<MonthCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The read parameters of `one-group`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OneGroupParams {
    /// The property whose groups the items are; absent when an item is a whole month and one property.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Common")]
    pub by: Option<Common>,
}

/// What the relays of a group have in common. `operator` and `software` are what the relays state; the others are of their
/// names and addresses. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Common {
    /// The name of the host.
    Host,
    /// The IP address that answered the newest check.
    Address,
    /// The autonomous system of that address.
    Asn,
    /// The country of that address.
    Country,
    Network,
    /// The key of the operator in the NIP-11 document.
    Operator,
    /// The software in the NIP-11 document.
    Software,
}

impl Common {
    /// From the narrowest place to the widest, then what the relays state.
    pub const EVERY: [Common; 7] = [
        Common::Host,
        Common::Address,
        Common::Asn,
        Common::Country,
        Common::Network,
        Common::Operator,
        Common::Software,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Common::Host => "host",
            Common::Address => "address",
            Common::Asn => "asn",
            Common::Country => "country",
            Common::Network => "network",
            Common::Operator => "operator",
            Common::Software => "software",
        }
    }
}

/// One item: the events of one month in one group each, or a month that is not recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum OneGroupItem {
    Counted(OneGroup),
    NotRecorded(NotRecorded<OneGroup>),
}

/// The events of one month whose every holder is in one group: of any group, or of the group `name`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OneGroup {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    pub by: Common,
    /// The group: the name of the host or of the network, the address, the number of the AS, the code of the country, the
    /// key of the operator, the software; `cdn:<provider>` for an address of a CDN; the URL of a relay of which the property
    /// is not known, as it is a group of its own. Null for all groups together.
    pub name: Option<String>,
    /// The events with every holder in one group; null, as `notes` and `share`, with `not_measured` in `missing` when the
    /// census knew the property of no relay: each relay is a group of its own then.
    pub events: Option<u64>,
    /// Of them, the events of kind 1; null with `not_collected` when there is none and the kind is not collected.
    pub notes: Option<u64>,
    /// Of them, the events on exactly one relay, which no property changes.
    pub on_one_relay: u64,
    /// Of them, those on one relay of which the property is not known.
    pub not_known: u64,
    /// The events of the month with a holder: what `events` is a part of.
    pub of_events: u64,
    /// `events / of_events`.
    pub share: Option<f64>,
    /// The words of `events`, `notes` and `share` that are null; else empty.
    pub missing: Missing,
}

impl PageItem for OneGroupItem {
    type Key = (Common, Option<String>);

    fn key(&self) -> (&str, Option<(Common, Option<String>)>) {
        match self {
            OneGroupItem::Counted(g) => (&g.month, Some((g.by, g.name.clone()))),
            OneGroupItem::NotRecorded(m) => (&m.month, None),
        }
    }
}

impl MonthRow for OneGroup {
    const NAME: &'static str = "OneGroup";
    const COLUMNS: &'static [&'static str] = &[
        "as_of",
        "by",
        "name",
        "events",
        "notes",
        "on_one_relay",
        "not_known",
        "of_events",
        "share",
    ];
}
