//! The documents of docs/spec/api.md#documents: one Rust type per schema, serde and schemars. The CLI renders text
//! from them; serve writes them as JSON; neither adds a fact.
//!
//! A document that a held-out script reads has its generated schema committed as
//! `crates/core/schemas/<name>-<major>.json` (docs/spec/code.md#migrations).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// The value of `format` of one document: one variant, so no other string reads as that document.
macro_rules! format_word {
    ($name:ident, $text:literal) => {
        /// The value of `format`: no other string reads as this document.
        #[derive(
            Clone,
            Copy,
            Debug,
            PartialEq,
            Eq,
            serde::Serialize,
            serde::Deserialize,
            schemars::JsonSchema,
        )]
        pub enum $name {
            #[serde(rename = $text)]
            V1,
        }
    };
}

mod author;
mod count;
mod coverage;
mod cut;
mod event;
mod events;
mod failed;
mod fields;
mod hidden;
mod index;
mod kinds;
mod links;
mod meta;
mod page;
mod presence;
mod problem;
mod rank;
mod relay;
mod relay_facts;
mod stats;
mod status;
mod status_hours;

pub use author::{
    AuthorCounts, AuthorDoc, AuthorEvents, AuthorFormat, AuthorMarked, AuthorRank, AuthorRankRun,
    CHECKED_EVENTS, DeclaredRelay, DeclaredRelayFields, DeletionRequest, DeletionRequests,
    DeletionTarget, FollowsChange, FoundOn, KindEvents, Marker, MonthEvents, OutboxError,
    OutboxReason, Profile, RankState, RelaysPerEvent, declared,
};
pub use count::{
    Behind, CountBasis, CountCoverage, CountDoc, CountFormat, CountGroup, DayCount, GroupBy,
    KindCount,
};
pub use coverage::{
    CoverageDoc, CoverageFormat, CoverageItems, MethodCoverage, MonthRelayCounts, MonthRelays,
    RelayCoverage, Window,
};
pub use cut::{
    AnswerRange, Citation, Cited, Complete, CountBy, Cut, Denominator, FirstCount, KeptMonth,
    METHODS, Question, Rebuilding, Source, sats, slug, thousands,
};

pub use event::{
    ByMethod, EventBody, EventDoc, EventFormat, EventLinks, EventPresence, EventRelay,
    EventRelaysDoc, EventRelaysFormat, EventRequest, Marks, PresenceWord, Proof, ProofSession,
    References, RelaySighting, RemovalCause, RetentionCause, RetentionProof, SightingCounts,
    Stored, Transition, TransitionState, UnknownReason, Verified, VerifiedAt,
};
pub use events::{EventItem, EventsDoc, EventsFormat, SeenOn};
pub use failed::{DISCOVERY, FailedTable, FailedWhy, failed_first};
pub use fields::labels;
pub use hidden::NamesRelays;
pub use index::{
    IndexDoc, IndexFormat, IndexLinks, IndexRoute, ResolveDoc, ResolveFormat, Resolved,
    ResolvedType, RouteAccess,
};
pub use kinds::{KindItem, KindsDoc, KindsFormat, kinds_named, kinds_of_registry};
pub use links::{Link, Links, MAX_TARGET, SelfLink, StatsLinks};
pub use meta::{
    BudgetLimits, CallerLimits, CensusSurface, CollectPeriod, CollectionOf, CollectionRole,
    CollectionScope, EngineSchemas, IdentityWords, ImportRun, LevelRule, MetaDoc, MetaFormat,
    Nip85Surface, PageLimits, QuotaLimits, QuotaUnit, RankSurface, RecordSpan, SearchAnalyzer,
    SearchSurface, Software, StatisticsState, Surfaces,
};
pub use page::{Cost, Costed, DEFAULT_LIMIT, Page, StatsPage};
pub use presence::{
    CountError, GoneByCause, Presence, PresenceCounts, UnknownByReason, WriteRelayCounts,
    WriteRelays,
};
use presence::{add_up, sum};
pub use problem::{
    AvailableDays, Budget, Estimate, Fits, Instead, ProblemDoc, ProblemField, ProblemFormat,
    ProblemType, Quota, Sought, quoted,
};
pub use rank::{
    EstimateMeaning, EstimateRun, EstimatedKey, RankDoc, RankEstimateDoc, RankEstimateFormat,
    RankFormat, RankedKey,
};
pub use relay::{
    AddressCounts, Announced, Asked, CheckItem, CheckType, ChecksDoc, ChecksFormat, Collection,
    DayEvents, Discovered, DnsCheck, GeoCheck, HealthDay, History, HttpCheck, KindRange, Latency,
    Latest, Limitation, Limited, LimitedAnswer, LimitedRounds, Live, LiveSocket, NetCheck,
    Nip11Check, Nip11DocFormat, Nip11Format, Nip11Version, Nip11VersionDoc, Nip11VersionsDoc,
    OpenCheck, OpenSuccess, Pace, PaceFields, Phases, ProbeCheck, Reach, ReadCheck, Received,
    Refused, RefusedAnswer, RefusedBy, RegistryCounts, RelayAlert, RelayCount, RelayCountsDoc,
    RelayCountsFormat, RelayDoc, RelayFormat, RelayItem, RelayLinks, RelayScope, RelaysBy,
    RelaysDoc, RelaysFormat, RemovalFields, Removals, RetentionEntry, RuleError, ScopeCounts,
    SeenOnNoOther, SessionItem, SessionsDoc, SessionsFormat, Sockets, SslCheck, Vantage,
    WriteProbe, YesNoUnknown, refuses_live, without_tags,
};
pub use relay_facts::{
    ArrivedFirst, Asks, DeclaredBy, DmWithoutAuth, HistoryReach, HistoryState, KindKept, ProbeRead,
    ProbeWrite, RelayAccess, RelayKeeps, RelayWrites, Written, software_name,
};
pub use stats::{
    AUTHOR_SHARE, Against, AnalyticsError, AnnouncedAnswers, ArrivalDelay, ArrivalSpread,
    ArrivalSpreadDoc, ArrivalSpreadFields, ArrivalSpreadFormat, ArrivalSpreadItem,
    ArrivalSpreadMeaning, AuthorCell, AuthorCellFields, AuthorVolume, AuthorVolumeDoc,
    AuthorVolumeFormat, AuthorVolumeMeaning, AuthorVolumeNumbers, AuthorVolumeThen, AuthorsDoc,
    AuthorsFormat, AuthorsMeaning, AuthorsPerPeriod, AuthorsThen, Axis, Built, By, ByParams,
    CensusFact, CensusScope, Change, CitedDoc, CitedEvent, CitedFormat, CitedMeaning, CitedParams,
    ClaimedAbsentAnswers, Common, Compare, CompareParams, Compared, ContentGroups, Counted, Delay,
    DelayBounds, DelayBoundsFields, DelayBucket, DelayMeaning, DeletionCompliance,
    DeletionComplianceDoc, DeletionComplianceFields, DeletionComplianceFormat,
    DeletionComplianceItem, DeletionComplianceMeaning, Deletions, DeletionsDoc, DeletionsFormat,
    DeletionsMeaning, DeletionsThen, EventsMeaning, EventsNumbers, EventsParams, EventsPerPeriod,
    EventsThen, Explanation, Explanations, Form, GROUP_CONTAINMENT, GROUP_MIN_SHARED, Grain,
    Headline, IndexItem, IndexOfStatsLinks, IndexParam, Items, KBand, KeptState, KindGroup,
    KindMonth, LEFT_OUT, Late, MIN_ANSWERS, MIN_CHECKS, Marked, MonthCoverage, MonthGroups,
    MonthKindCoverage, MonthRow, Moved, NoHolderLeft, NoHolderLeftDoc, NoHolderLeftFields,
    NoHolderLeftFormat, NoHolderLeftItem, NoHolderLeftMeaning, NoParams, NotRecorded, NotStored,
    Now, Number, OneGroup, OneGroupDoc, OneGroupFormat, OneGroupItem, OneGroupMeaning,
    OneGroupParams, Only, OverlapDoc, OverlapFormat, OverlapMeaning, OverlapPair, OverlapParams,
    PageItem, ParamValue, Period, PeriodParams, QUESTIONS, QuestionLinks, REACH_DAYS, RELAY_SHARE,
    Reference, RelayCensus, RelayCensusDoc, RelayCensusFormat, RelayCensusMeaning,
    RelayCensusParams, RelayMeaning, RelayOverlap, RelayReach, RelayReachDoc, RelayReachDocFields,
    RelayReachFormat, RelayReachMeaning, RelayReachParams, RelaysBucket, Replication,
    ReplicationDoc, ReplicationFormat, ReplicationMeaning, ReplicationNumbers, ReplicationThen,
    SUMMARY_ASKS, SelectiveAbsence, SelectiveAbsenceDoc, SelectiveAbsenceFields,
    SelectiveAbsenceFormat, SelectiveAbsenceItem, SelectiveAbsenceMeaning, SelectiveAbsenceParams,
    Shown, ShownCoverage, SpotCheckCounts, SpotChecks, SpotChecksDoc, SpotChecksDocFields,
    SpotChecksFormat, SpotChecksMeaning, SpotChecksParams, SpreadBounds, SpreadBucket,
    SpreadEvents, StatedLimit, StatedLimitFields, StatsDelayDoc, StatsDelayFormat, StatsEventsDoc,
    StatsEventsFormat, StatsIndexDoc, StatsIndexFormat, StatsQuestion, StatsRelayDoc,
    StatsRelayFormat, StatsSummaryDoc, StatsSummaryFormat, SummaryItem, SummaryLinks,
    SummaryMeaning, SummaryParams, Targets, Theme, Unit, Unverified, VolumeBucket, ZapClass,
    ZapTarget, Zaps, ZapsDoc, ZapsDocFields, ZapsFormat, ZapsMeaning, known_removed, known_share,
    not_audited, params_slot, questions_of_the_build, share, top_shares,
};
pub use status::{
    AccessMode, Alert, AlertSeverity, BackupStatus, Broken, CensusRelays, CensusStatus,
    CollectRelays, CollectStatus, Delivery, Disk, EndedAlert, Governor, HeavyMigration, HeavyState,
    HistoryLeft, HistoryWaits, Imported, IndexStep, Ingest, JobWait, KeepNext, Lag, MaintainStatus,
    Memory, MemoryLimit, MemoryUse, NetworkPace, NextJob, NoLiveRelays, OpenPrune, Pending,
    PresentLeft, RankOver, RankRun, RankStatus, RefetchEnded, RefetchOpen, Refetches, RoleState,
    Roles, SchemaVersions, Seen, ServeStatus, SetupGap, SetupId, SetupState, Sightings, SpaceWait,
    StatusDoc, StatusFormat, StopReason, TextIndex, TextIndexStop, Traffic, Verdict, VerdictState,
    VerifyCycle, every_key_required,
};
pub use status_hours::{Last, StatusHour, StatusHoursDoc, StatusHoursFormat};

/// One document type of core.
#[derive(Clone, Copy, Debug)]
pub struct Document {
    /// The argument of `bigbrotr schema json`: `<name>` of `"format": "bigbrotr.<name>/<major>"`.
    pub name: &'static str,
    pub major: u32,
    /// The JSON Schema that schemars generates from the Rust type.
    pub schema: fn() -> Schema,
}

/// Every document type of core.
pub const DOCUMENTS: &[Document] = &[
    Document {
        name: "status",
        major: 1,
        schema: schema_of::<StatusDoc>,
    },
    Document {
        name: "status.hours",
        major: 1,
        schema: schema_of::<StatusHoursDoc>,
    },
    Document {
        name: "meta",
        major: 1,
        schema: schema_of::<MetaDoc>,
    },
    Document {
        name: "index",
        major: 1,
        schema: schema_of::<IndexDoc>,
    },
    Document {
        name: "resolve",
        major: 1,
        schema: schema_of::<ResolveDoc>,
    },
    Document {
        name: "event",
        major: 1,
        schema: schema_of::<EventDoc>,
    },
    Document {
        name: "event_relays",
        major: 1,
        schema: schema_of::<EventRelaysDoc>,
    },
    Document {
        name: "relays",
        major: 1,
        schema: schema_of::<RelaysDoc>,
    },
    Document {
        name: "relay",
        major: 1,
        schema: schema_of::<RelayDoc>,
    },
    Document {
        name: "sessions",
        major: 1,
        schema: schema_of::<SessionsDoc>,
    },
    Document {
        name: "checks",
        major: 1,
        schema: schema_of::<ChecksDoc>,
    },
    Document {
        name: "relay_counts",
        major: 1,
        schema: schema_of::<RelayCountsDoc>,
    },
    Document {
        name: "nip11",
        major: 1,
        schema: schema_of::<Nip11VersionsDoc>,
    },
    Document {
        name: "nip11_doc",
        major: 1,
        schema: schema_of::<Nip11VersionDoc>,
    },
    Document {
        name: "problem",
        major: 1,
        schema: schema_of::<ProblemDoc>,
    },
    Document {
        name: "events",
        major: 1,
        schema: schema_of::<EventsDoc>,
    },
    Document {
        name: "count",
        major: 1,
        schema: schema_of::<CountDoc>,
    },
    Document {
        name: "author",
        major: 1,
        schema: schema_of::<AuthorDoc>,
    },
    Document {
        name: "kinds",
        major: 1,
        schema: schema_of::<KindsDoc>,
    },
    Document {
        name: "coverage",
        major: 1,
        schema: schema_of::<CoverageDoc>,
    },
    Document {
        name: "stats",
        major: 1,
        schema: schema_of::<StatsIndexDoc>,
    },
    Document {
        name: "stats.summary",
        major: 1,
        schema: schema_of::<StatsSummaryDoc>,
    },
    Document {
        name: "stats.events",
        major: 1,
        schema: schema_of::<StatsEventsDoc>,
    },
    Document {
        name: "stats.replication",
        major: 1,
        schema: schema_of::<ReplicationDoc>,
    },
    Document {
        name: "stats.author_volume",
        major: 1,
        schema: schema_of::<AuthorVolumeDoc>,
    },
    Document {
        name: "stats.authors",
        major: 1,
        schema: schema_of::<AuthorsDoc>,
    },
    Document {
        name: "stats.cited",
        major: 1,
        schema: schema_of::<CitedDoc>,
    },
    Document {
        name: "stats.delay",
        major: 1,
        schema: schema_of::<StatsDelayDoc>,
    },
    Document {
        name: "stats.deletions",
        major: 1,
        schema: schema_of::<DeletionsDoc>,
    },
    Document {
        name: "stats.overlap",
        major: 1,
        schema: schema_of::<OverlapDoc>,
    },
    Document {
        name: "stats.relay",
        major: 1,
        schema: schema_of::<StatsRelayDoc>,
    },
    Document {
        name: "stats.arrival_spread",
        major: 1,
        schema: schema_of::<ArrivalSpreadDoc>,
    },
    Document {
        name: "stats.spot_checks",
        major: 1,
        schema: schema_of::<SpotChecksDoc>,
    },
    Document {
        name: "stats.deletion_compliance",
        major: 1,
        schema: schema_of::<DeletionComplianceDoc>,
    },
    Document {
        name: "stats.no_holder_left",
        major: 1,
        schema: schema_of::<NoHolderLeftDoc>,
    },
    Document {
        name: "stats.selective_absence",
        major: 1,
        schema: schema_of::<SelectiveAbsenceDoc>,
    },
    Document {
        name: "stats.relay_reach",
        major: 1,
        schema: schema_of::<RelayReachDoc>,
    },
    Document {
        name: "stats.relay_census",
        major: 1,
        schema: schema_of::<RelayCensusDoc>,
    },
    Document {
        name: "stats.one_group",
        major: 1,
        schema: schema_of::<OneGroupDoc>,
    },
    Document {
        name: "stats.zaps",
        major: 1,
        schema: schema_of::<ZapsDoc>,
    },
    Document {
        name: "rank",
        major: 1,
        schema: schema_of::<RankDoc>,
    },
    Document {
        name: "rank_estimate",
        major: 1,
        schema: schema_of::<RankEstimateDoc>,
    },
];

/// The value of a key that is present (`deserialize_with`), so an absent key stays the `default`, `None`: `null` is a
/// value only where `T` is an `Option`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// The type of a document: it knows the `format` that the document begins with.
pub trait Named: JsonSchema {
    /// `bigbrotr.<name>/<major>`, or an empty text for a type that is no document.
    fn format() -> String;
}

impl<T: JsonSchema> Named for T {
    fn format() -> String {
        let schema = schema_of::<T>();
        let format = schema.get("$id").and_then(Value::as_str);
        format.unwrap_or_default().to_owned()
    }
}

/// The words of a closed list, as the documents and the parameters write them.
pub fn words<T: JsonSchema>() -> Vec<Value> {
    let schema = schemars::schema_for!(T);
    let list = |key: &str| schema.get(key).and_then(Value::as_array);
    let plain = list("enum").into_iter().flatten().cloned();
    // a word with a comment of its own is a branch
    let told = list("oneOf")
        .into_iter()
        .flatten()
        .flat_map(|branch| match branch.get("const") {
            Some(word) => vec![word.clone()],
            None => branch["enum"].as_array().cloned().unwrap_or_default(),
        });
    plain.chain(told).collect()
}

/// The JSON Schema of every document (`Document::schema`), as the binary writes it: `$id` is the name of its format, and
/// every key that is always written is required, also one that can be null (docs/spec/api.md#conventions, "Unknown is not
/// zero"), and each has its title and its description (docs/spec/api.md#openapi).
pub fn schema_of<T: JsonSchema>() -> Schema {
    let mut schema = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>();
    let format = schema
        .pointer("/properties/format/$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix('#'))
        .and_then(|def| schema.pointer(&format!("{def}/enum/0")))
        .cloned();
    if let Some(format) = format {
        schema.insert("$id".to_owned(), format);
    }
    fields::describe(&mut schema);
    schema
}

// docs/spec/api.md#conventions, "Missing words".
/// Why a value is missing. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissingWord {
    /// Provenance off.
    NotRecorded,
    /// The kind is `skip`, the relay is outside the collected set, or the installation runs only the census.
    NotCollected,
    /// No `ok` audit covers it.
    NotAudited,
    /// The write probe is off, or it has not come to the relay yet.
    NotTested,
    /// The census or the job that measures it is off, an input kind is stored at `meta`, or no month asked for is one
    /// that the monthly job counts by itself.
    NotMeasured,
    /// The job counts it, and has not come to it: before the first closed insert day, what came after the last, and a
    /// month that has not ended.
    NotYet,
    /// The job tried to count it, and failed: it tries again.
    Failed,
    /// An `as_of` before the current cut asks for a part whose table keeps only its last state.
    NotKeptPerInsertDay,
    /// The count does not fit the budget of the request.
    OverBudget,
    /// The engine that holds it did not give it in the time that a screen waits.
    NotRead,
    /// The program has no login for the engine that holds it, so nobody asked.
    NoLogin,
    /// Every kind of the filter is one that a public installation shows only with a token.
    RestrictedKind,
    /// A scan found the event: it reads the body only.
    NotScanned,
}

impl MissingWord {
    /// The number comes with a later count, by its own time or after a try that failed.
    pub fn is_to_come(self) -> bool {
        matches!(self, MissingWord::NotYet | MissingWord::Failed)
    }

    /// The words of it on every surface, in the place of a number: four at most (docs/spec/web.md#states).
    pub fn label(self) -> &'static str {
        match self {
            MissingWord::NotRecorded => "not recorded",
            MissingWord::NotCollected => "not collected",
            MissingWord::NotAudited => "not asked again yet",
            MissingWord::NotTested => "not tested",
            MissingWord::NotMeasured => "not measured here",
            MissingWord::NotYet => "not counted yet",
            MissingWord::Failed => "failed, tried again",
            MissingWord::NotKeptPerInsertDay => "not kept by day",
            MissingWord::OverBudget => "over budget",
            MissingWord::NotRead => "not read this time",
            MissingWord::NoLogin => "no login here",
            MissingWord::RestrictedKind => "needs a token",
            MissingWord::NotScanned => "not in a scan",
        }
    }

    /// The same as the end of a sentence about many things: "The events of each kind … are not counted yet".
    pub fn clause(self) -> &'static str {
        match self {
            MissingWord::NotRecorded => "are not recorded",
            MissingWord::NotCollected => "are not collected",
            MissingWord::NotAudited => "were not asked again yet",
            MissingWord::NotTested => "are not tested",
            MissingWord::NotMeasured => "are not measured here",
            MissingWord::NotYet => "are not counted yet",
            MissingWord::Failed => "could not be counted",
            MissingWord::NotKeptPerInsertDay => "are not kept by day",
            MissingWord::OverBudget => "do not fit the budget of one request",
            MissingWord::NotRead => "could not be read this time",
            MissingWord::NoLogin => "cannot be read here",
            MissingWord::RestrictedKind => "need a token",
            MissingWord::NotScanned => "are not in a scan",
        }
    }
}

/// `missing`: the path of each `null` field that is missing for a known cause, with its word, in the order of the
/// fields; an empty object when nothing is missing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Missing(pub Vec<(String, MissingWord)>);

impl Missing {
    const DESCRIPTION: &str = "Why a field is null, for each null with a known cause: the path of the field and the word of the cause. Empty when nothing is missing.";
}

impl Serialize for Missing {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (path, word) in &self.0 {
            map.serialize_entry(path, word)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Missing {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Missing, D::Error> {
        struct InOrder;

        impl<'de> Visitor<'de> for InOrder {
            type Value = Missing;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of tokens of missing")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Missing, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    out.push(entry);
                }
                Ok(Missing(out))
            }
        }

        deserializer.deserialize_map(InOrder)
    }
}

impl JsonSchema for Missing {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Missing".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        // The schema of a map from path to word; the order is the serializer's.
        let mut schema = <BTreeMap<String, MissingWord>>::json_schema(generator);
        schema.insert("description".to_owned(), Missing::DESCRIPTION.into());
        schema
    }
}

// docs/spec/config.md#provenance.
/// `provenance` of the event's insert period. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    All,
    Off,
}

impl Provenance {
    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::All => "all",
            Provenance::Off => "off",
        }
    }
}

// docs/spec/api.md#conventions, "Relay words".
/// Who is contacted. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RelayState {
    Active,
    Dormant,
    Alias,
    Blocked,
}

/// How the last rounds went, from this installation; `down` reads "unreachable from this installation". A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Up,
    Down,
    Unknown,
}

impl Health {
    pub fn as_str(self) -> &'static str {
        match self {
            Health::Up => "up",
            Health::Down => "down",
            Health::Unknown => "unknown",
        }
    }
}

/// The network of a relay. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    Clearnet,
    Tor,
    I2p,
    Loki,
}

impl Network {
    pub fn as_str(self) -> &'static str {
        match self {
            Network::Clearnet => "clearnet",
            Network::Tor => "tor",
            Network::I2p => "i2p",
            Network::Loki => "loki",
        }
    }
}

impl From<crate::url::Network> for Network {
    fn from(n: crate::url::Network) -> Network {
        use crate::url::Network as Url;
        match n {
            Url::Clearnet => Network::Clearnet,
            Url::Tor => Network::Tor,
            Url::I2p => Network::I2p,
            Url::Loki => Network::Loki,
        }
    }
}

// docs/spec/census.md#check-result.
/// The status of a census check. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Fail,
    Skip,
    Unknown,
}

/// Every key of a schema, as a path (`roles.collect.state`; `[]` stands for the items of an array), with its JSON
/// types joined by `|` (`integer|null`). A `$ref` is followed, so the names of the Rust types do not count.
pub fn keys(schema: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    visit(schema, &mut |path, _, node| {
        let types: Vec<&str> = types(schema, node, 0).into_iter().collect();
        out.insert(path.to_owned(), types.join("|"));
    });
    out
}

// A path or a chain of variants this deep is a recursive type; the documents have none, and the walk must end.
const MAX_DEPTH: usize = 32;

/// What a walk does at a key: its path, its schema as the property has it, and the one that a `$ref` of it points to.
type See<'a> = &'a mut dyn FnMut(&str, &Value, &Value);

/// Shows every key of a schema to `see`.
fn visit(schema: &Value, see: See<'_>) {
    walk(schema, schema, "", see);
}

fn walk(root: &Value, property: &Value, path: &str, see: See<'_>) {
    if path.matches(['.', '[']).count() > MAX_DEPTH {
        return;
    }
    let node = resolve(root, property);
    if !path.is_empty() {
        see(path, property, node);
    }
    for variant in variants(node) {
        walk_children(root, resolve(root, variant), path, see);
    }
    walk_children(root, node, path, see);
}

fn walk_children(root: &Value, node: &Value, path: &str, see: See<'_>) {
    if let Some(properties) = node.get("properties").and_then(Value::as_object) {
        for (key, child) in properties {
            let child_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            walk(root, child, &child_path, see);
        }
    }
    if let Some(items) = node.get("items") {
        walk(root, items, &format!("{path}[]"), see);
    }
}

/// The JSON types a value of `node` can have: from `type`, `const`, `enum` and the variants, `depth` variants down.
fn types<'a>(root: &'a Value, node: &'a Value, depth: usize) -> BTreeSet<&'a str> {
    let mut set = BTreeSet::new();
    if depth > MAX_DEPTH {
        return set;
    }
    match node.get("type") {
        Some(Value::String(t)) => {
            set.insert(t.as_str());
        }
        Some(Value::Array(list)) => set.extend(list.iter().filter_map(Value::as_str)),
        _ => {}
    }
    let constants = node.get("const").into_iter();
    let listed = node
        .get("enum")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    set.extend(constants.chain(listed).map(|v| -> &'a str { json_type(v) }));
    for variant in variants(node) {
        set.extend(types(root, resolve(root, variant), depth + 1));
    }
    set
}

fn variants(node: &Value) -> impl Iterator<Item = &Value> {
    ["anyOf", "oneOf", "allOf"]
        .into_iter()
        .filter_map(|k| node.get(k).and_then(Value::as_array))
        .flatten()
}

/// The schema that a local `$ref` (`#/$defs/Name`) points to; any other node as it is.
fn resolve<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    match node
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix('#'))
    {
        Some(pointer) => root.pointer(pointer).unwrap_or(node),
        None => node,
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
