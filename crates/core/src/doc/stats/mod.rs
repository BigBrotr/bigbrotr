//! The statistics documents (docs/spec/api.md#res-stats), one per question: `bigbrotr.stats.<question>/1`. They have
//! one key order: `format`, `meaning`, `params`, the fields of the question, `items`, `coverage` (the documents whose
//! numbers depend on what was asked, docs/spec/api.md#denominators), `missing`, how complete the tables are
//! ([`Complete`](super::Complete)), `kept` (the questions that read a table of the monthly job), what to cite
//! ([`Citation`](super::Citation)), `next` and `plan`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{present, sum};
use crate::Kind;
use crate::kinds::Family;

mod arrival_spread;
mod author_volume;
mod authors;
mod cited;
mod compare;
mod delay;
mod deletion_compliance;
mod deletions;
mod events;
mod headline;
mod index;
mod meaning;
mod no_holder_left;
mod one_group;
mod overlap;
mod relay;
mod relay_census;
mod relay_reach;
mod replication;
mod selective_absence;
mod spot_checks;
mod zaps;

pub use arrival_spread::{
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadFormat, KBand, SpreadBounds, SpreadBucket,
    SpreadEvents,
};
pub use author_volume::{
    AuthorVolume, AuthorVolumeDoc, AuthorVolumeFormat, AuthorVolumeNumbers, AuthorVolumeThen,
    ByParams, VolumeBucket, top_shares,
};
pub use authors::{AuthorsDoc, AuthorsFormat, AuthorsPerPeriod, AuthorsThen};
pub use cited::{CitedDoc, CitedEvent, CitedFormat, CitedParams, Only, Reference};
pub use compare::{Against, Compare, CompareParams};
pub use delay::{
    Delay, DelayBounds, DelayBoundsFields, DelayBucket, Late, StatsDelayDoc, StatsDelayFormat,
};
pub use deletion_compliance::{
    DeletionCompliance, DeletionComplianceDoc, DeletionComplianceFormat,
};
pub use deletions::{Deletions, DeletionsDoc, DeletionsFormat, DeletionsThen, Marked, Targets};
pub use events::{
    EventsNumbers, EventsParams, EventsPerPeriod, EventsThen, StatsEventsDoc, StatsEventsFormat,
};
pub use headline::{
    Change, Compared, Grain, Headline, Moved, Number, Shown, ShownCoverage, StatsSummaryDoc,
    StatsSummaryFormat, SummaryItem, SummaryLinks, SummaryMeaning, SummaryParams, Unit,
};
pub use index::{
    Axis, IndexItem, IndexOfStatsLinks, IndexParam, KeptState, Now, ParamValue, QuestionLinks,
    StatsIndexDoc, StatsIndexFormat,
};
pub use meaning::{
    AUTHOR_SHARE, ArrivalSpreadMeaning, AuthorVolumeMeaning, AuthorsMeaning, Built, CitedMeaning,
    Counted, DelayMeaning, DeletionComplianceMeaning, DeletionsMeaning, EventsMeaning,
    GROUP_CONTAINMENT, GROUP_MIN_SHARED, MIN_ANSWERS, MIN_CHECKS, NoHolderLeftMeaning,
    OneGroupMeaning, OverlapMeaning, QUESTIONS, REACH_DAYS, RELAY_SHARE, RelayCensusMeaning,
    RelayMeaning, RelayReachMeaning, ReplicationMeaning, SUMMARY_ASKS, SelectiveAbsenceMeaning,
    SpotChecksMeaning, StatsQuestion, Theme, ZapsMeaning, built as questions_of_the_build,
};
pub use no_holder_left::{NoHolderLeft, NoHolderLeftDoc, NoHolderLeftFormat};
pub use one_group::{Common, OneGroup, OneGroupDoc, OneGroupFormat, OneGroupParams};
pub use overlap::{
    ContentGroups, Form, MonthGroups, NotStored, OverlapDoc, OverlapFormat, OverlapPair,
    OverlapParams,
};
pub use relay::{ArrivalDelay, KindMonth, RelayOverlap, StatsRelayDoc, StatsRelayFormat};
pub use relay_census::{
    CensusFact, CensusScope, RelayCensus, RelayCensusDoc, RelayCensusFormat, RelayCensusParams,
};
pub use relay_reach::{RelayReach, RelayReachDoc, RelayReachFormat, RelayReachParams};
pub use replication::{
    RelaysBucket, Replication, ReplicationDoc, ReplicationFormat, ReplicationNumbers,
    ReplicationThen,
};
pub use selective_absence::{
    AuthorCell, Explanation, Explanations, SelectiveAbsence, SelectiveAbsenceDoc,
    SelectiveAbsenceFormat, SelectiveAbsenceParams, StatedLimit, known_removed, known_share,
    not_audited,
};
pub use spot_checks::{
    AnnouncedAnswers, ClaimedAbsentAnswers, SpotCheckCounts, SpotChecks, SpotChecksDoc,
    SpotChecksFormat, SpotChecksParams,
};
pub use zaps::{Unverified, ZapClass, ZapTarget, Zaps, ZapsDoc, ZapsFormat};

/// The words of a kind that a question never counts, on every surface (docs/spec/web.md#states).
pub const LEFT_OUT: &str = "not counted for this kind";

/// The coverage of one month in the kind-less form: the denominator of the counts of that month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MonthCoverage {
    /// `YYYY-MM`.
    pub month: String,
    pub relays_covered: u64,
    pub relays_collected: u64,
    // docs/spec/statistics.md#coverage.
    /// Null when the collected relays have no events in the 3 months before.
    pub weighted_share: Option<f64>,
    pub low_coverage: bool,
}

/// The coverage of one month for one kind: the denominator of `replication`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MonthKindCoverage {
    /// `YYYY-MM`.
    pub month: String,
    /// The kind number.
    pub kind: u16,
    pub relays_covered: u64,
    pub relays_collected: u64,
    // docs/spec/statistics.md#coverage.
    /// Null when the collected relays have no events in the 3 months before.
    pub weighted_share: Option<f64>,
    pub low_coverage: bool,
}

/// A period of `events` and `authors`, by `created_at`. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    Month,
}

/// What one item of `events` and of `author-volume` counts together. An open list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum By {
    #[default]
    Kind,
    Nip,
    Family,
    /// Every kind.
    All,
}

/// The group of an item: the keys that `by` asks for, and no other.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindGroup {
    /// With `by=kind` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u16")]
    pub kind: Option<u16>,
    /// With `by=kind` alone: the name of the kind in the kind registry; null for a kind that no line of it names.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<String>")]
    pub name: Option<Option<String>>,
    /// With `by=kind` and `by=nip`: the NIP that defines the kind, or the kinds; null when none does.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<String>")]
    pub nip: Option<Option<String>>,
    /// With `by=kind` and `by=family`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Family")]
    pub family: Option<Family>,
}

impl KindGroup {
    /// The keys that an item has with `by`, in their order.
    pub fn keys(by: By) -> &'static [&'static str] {
        match by {
            By::Kind => &["kind", "name", "nip", "family"],
            By::Nip => &["nip"],
            By::Family => &["family"],
            By::All => &[],
        }
    }

    /// The group of one kind, with what the registry says of it.
    pub fn of_kind(kind: Kind) -> KindGroup {
        let word = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        KindGroup {
            kind: Some(kind.0),
            name: Some(word(kind.name())),
            nip: Some(word(kind.nip())),
            family: Some(kind.family()),
        }
    }

    /// The kinds of one NIP; `None`: those that no NIP defines.
    pub fn of_nip(nip: Option<String>) -> KindGroup {
        KindGroup {
            nip: Some(nip),
            ..KindGroup::default()
        }
    }

    pub fn of_family(family: Family) -> KindGroup {
        KindGroup {
            family: Some(family),
            ..KindGroup::default()
        }
    }
}

/// `params` of a question with the read parameter `period`: an item has only its `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PeriodParams {
    pub period: Period,
    /// Absent when no comparison was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Compare")]
    pub compare: Option<Compare>,
}

/// `params` of a question without read parameters: `{}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoParams {}

/// The denominator slot of `cite` (docs/spec/api.md#cut) from the `params` of the answer: each member as `name value`
/// (`days 30 · min_checks 5 · network clearnet`), the value as the document prints it (`1.0`, `1e-7`), or `params none`
/// for `{}`. The pairs are in the order of the names, so each type of `params` has its fields in that order. An error
/// when `params` is not an object.
pub fn params_slot(params: &impl Serialize) -> Result<String, serde_json::Error> {
    let members: Map<String, Value> = serde_json::from_value(serde_json::to_value(params)?)?;
    if members.is_empty() {
        return Ok("params none".to_owned());
    }
    let pairs: Vec<String> = members
        .iter()
        .map(|(name, value)| match value {
            Value::String(word) => format!("{name} {word}"),
            other => format!("{name} {other}"),
        })
        .collect();
    Ok(pairs.join(" · "))
}

/// `part / whole`, `None` when `whole` is 0. Every integer of a document is below 2^53 (docs/spec/api.md#conventions),
/// so both counts are exact in f64 and the share is the one rounding of the division.
#[allow(clippy::as_conversions)]
pub fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}
