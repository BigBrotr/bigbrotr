//! The statistics documents (docs/spec/api.md#res-stats), one per question: `bigbrotr.stats.<question>/1`. They have
//! one key order: `format`, `meaning`, `params`, the fields of the question, `items`, `coverage` (the documents whose
//! numbers depend on what was asked, docs/spec/api.md#denominators), `missing`, how complete the tables are
//! ([`Complete`](super::Complete)), `kept` (the questions that read a table of the monthly job), what to cite
//! ([`Citation`](super::Citation)), `next` and `plan`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use super::{Missing, MissingWord, present, sum};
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
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadFields, ArrivalSpreadFormat, ArrivalSpreadItem,
    KBand, SpreadBounds, SpreadBucket, SpreadEvents,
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
    DeletionCompliance, DeletionComplianceDoc, DeletionComplianceFields, DeletionComplianceFormat,
    DeletionComplianceItem,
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
pub use no_holder_left::{
    NoHolderLeft, NoHolderLeftDoc, NoHolderLeftFields, NoHolderLeftFormat, NoHolderLeftItem,
};
pub use one_group::{Common, OneGroup, OneGroupDoc, OneGroupFormat, OneGroupItem, OneGroupParams};
pub use overlap::{
    ContentGroups, Form, MonthGroups, NotStored, OverlapDoc, OverlapFormat, OverlapPair,
    OverlapParams,
};
pub use relay::{ArrivalDelay, KindMonth, RelayOverlap, StatsRelayDoc, StatsRelayFormat};
pub use relay_census::{
    CensusFact, CensusScope, RelayCensus, RelayCensusDoc, RelayCensusFormat, RelayCensusParams,
};
pub use relay_reach::{
    RelayReach, RelayReachDoc, RelayReachDocFields, RelayReachFormat, RelayReachParams,
};
pub use replication::{
    RelaysBucket, Replication, ReplicationDoc, ReplicationFormat, ReplicationNumbers,
    ReplicationThen,
};
pub use selective_absence::{
    AuthorCell, AuthorCellFields, Explanation, Explanations, SelectiveAbsence, SelectiveAbsenceDoc,
    SelectiveAbsenceFields, SelectiveAbsenceFormat, SelectiveAbsenceItem, SelectiveAbsenceParams,
    StatedLimit, StatedLimitFields, known_removed, known_share, not_audited,
};
pub use spot_checks::{
    AnnouncedAnswers, ClaimedAbsentAnswers, SpotCheckCounts, SpotChecks, SpotChecksDoc,
    SpotChecksDocFields, SpotChecksFormat, SpotChecksParams,
};
pub use zaps::{Unverified, ZapClass, ZapTarget, Zaps, ZapsDoc, ZapsDocFields, ZapsFormat};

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

/// The rule of an item whose columns are never null.
const MISSES_NONE: &str = "an item with a value in each column misses none";

/// A row of a v0.8 document whose table reads `sightings`, so that its month can be not recorded: the name of its
/// schema and its columns after `month`, in order.
pub trait MonthRow {
    const NAME: &'static str;
    const COLUMNS: &'static [&'static str];
}

/// A month that is not recorded: provenance was off on an insert day that wrote an event of it
/// (docs/spec/statistics.md#rules, rule 7), so the table lacks the sightings of the month and no row of it is a
/// count. The item stands for every row of the month: each column of the row but `month` is null, and `missing`
/// names each with `not_recorded`, never a 0 and never a month left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRecorded<R> {
    /// `YYYY-MM`.
    pub month: String,
    row: PhantomData<fn() -> R>,
}

impl<R: MonthRow> NotRecorded<R> {
    pub fn new(month: String) -> NotRecorded<R> {
        NotRecorded {
            month,
            row: PhantomData,
        }
    }

    fn missing() -> Missing {
        Missing(
            R::COLUMNS
                .iter()
                .map(|c| ((*c).to_owned(), MissingWord::NotRecorded))
                .collect(),
        )
    }
}

impl<R: MonthRow> Serialize for NotRecorded<R> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(R::COLUMNS.len() + 2))?;
        map.serialize_entry("month", &self.month)?;
        for column in R::COLUMNS {
            map.serialize_entry(column, &())?;
        }
        map.serialize_entry("missing", &Self::missing())?;
        map.end()
    }
}

impl<'de, R: MonthRow> Deserialize<'de> for NotRecorded<R> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<NotRecorded<R>, D::Error> {
        let mut fields = BTreeMap::<String, Value>::deserialize(deserializer)?;
        let Some(Value::String(month)) = fields.remove("month") else {
            return Err(D::Error::custom("a month not recorded names its month"));
        };
        for column in R::COLUMNS {
            if fields.get(*column) != Some(&Value::Null) {
                return Err(D::Error::custom(format!(
                    "{column} is null in a month not recorded"
                )));
            }
        }
        let words: serde_json::Map<String, Value> = R::COLUMNS
            .iter()
            .map(|c| ((*c).to_owned(), json!(MissingWord::NotRecorded)))
            .collect();
        if fields.get("missing") != Some(&Value::Object(words)) {
            return Err(D::Error::custom(
                "missing names each column of a month not recorded with not_recorded, and nothing else",
            ));
        }
        Ok(NotRecorded::new(month))
    }
}

impl<R: MonthRow> JsonSchema for NotRecorded<R> {
    fn schema_name() -> Cow<'static, str> {
        format!("{}NotRecorded", R::NAME).into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let mut properties = serde_json::Map::new();
        properties.insert(
            "month".to_owned(),
            json!({ "description": "`YYYY-MM`.", "type": "string" }),
        );
        for column in R::COLUMNS {
            let text = "Null: the month is not recorded.";
            let null = json!({ "description": text, "type": "null" });
            properties.insert((*column).to_owned(), null);
        }
        let words: serde_json::Map<String, Value> = R::COLUMNS
            .iter()
            .map(|c| {
                (
                    (*c).to_owned(),
                    json!({ "description": "Why the field is null.", "const": MissingWord::NotRecorded }),
                )
            })
            .collect();
        properties.insert(
            "missing".to_owned(),
            json!({
                "description": Missing::DESCRIPTION,
                "type": "object",
                "properties": words,
                "required": R::COLUMNS,
            }),
        );
        let mut required = vec!["month"];
        required.extend(R::COLUMNS);
        required.push("missing");
        json_schema!({
            "description": "A month that is not recorded (provenance off): every column but `month` is null, named `not_recorded` in `missing`.",
            "type": "object",
            "properties": properties,
            "required": required,
        })
    }
}

/// An item of a v0.8 or v0.10 list: its month and, for a counted row, the rest of its key.
pub trait PageItem {
    type Key: Ord;
    /// The month, and the rest of the key; `None` for a month not recorded, which stands for every row of its
    /// month.
    fn key(&self) -> (&str, Option<Self::Key>);
}

/// The items of the list. A month that is not recorded is one item, and no other item is of that month.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    try_from = "Vec<I>",
    into = "Vec<I>",
    bound = "I: PageItem + Clone + Serialize + for<'d> Deserialize<'d>"
)]
#[schemars(inline)]
pub struct Items<I>(Vec<I>);

impl<I> Items<I> {
    /// The items, to write one in place: its key stays its own.
    pub(in crate::doc) fn iter_mut(&mut self) -> std::slice::IterMut<'_, I> {
        self.0.iter_mut()
    }
}

impl<I> std::ops::Deref for Items<I> {
    type Target = [I];

    fn deref(&self) -> &[I] {
        &self.0
    }
}

impl<I> From<Items<I>> for Vec<I> {
    fn from(items: Items<I>) -> Vec<I> {
        items.0
    }
}

impl<I: PageItem> TryFrom<Vec<I>> for Items<I> {
    type Error = AnalyticsError;

    fn try_from(list: Vec<I>) -> Result<Items<I>, AnalyticsError> {
        let mut not_recorded = BTreeSet::new();
        let mut counted = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for item in &list {
            let (month, key) = item.key();
            let apart = match key {
                None => not_recorded.insert(month) && !counted.contains(month),
                Some(key) => {
                    counted.insert(month);
                    keys.insert((month, key)) && !not_recorded.contains(month)
                }
            };
            if !apart {
                return Err(AnalyticsError {
                    row: month.to_owned(),
                    rule: "no two items have one key, and a month not recorded has no other item",
                });
            }
        }
        Ok(Items(list))
    }
}

/// Numbers of a v0.8 or v0.10 row that do not fit together, with the rule they break.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalyticsError {
    /// The row: `month relay kind` as far as the row has them.
    pub row: String,
    pub rule: &'static str,
}

impl fmt::Display for AnalyticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.row, self.rule)
    }
}

impl std::error::Error for AnalyticsError {}

/// `part / whole`, `None` when `whole` is 0. Every integer of a document is below 2^53 (docs/spec/api.md#conventions),
/// so both counts are exact in f64 and the share is the one rounding of the division.
#[allow(clippy::as_conversions)]
pub fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// A share read from text equals the one computed from its counts. The parser of `serde_json` may land one unit in
/// the last place away from a printed float of 17 digits, so a few units are allowed and nothing more.
fn same_share(read: Option<f64>, computed: Option<f64>) -> bool {
    match (read, computed) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= 4.0 * f64::EPSILON * b.abs(),
        _ => false,
    }
}
