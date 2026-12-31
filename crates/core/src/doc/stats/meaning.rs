//! The statistics questions, each declared once (docs/spec/api.md#res-stats-index): the theme that groups it, what its
//! numbers count, its sentence, the value of `meaning` of its document (what is counted, on which axis and among what),
//! and, for a question of this build, what a reader can ask of it and which number stands for it.

use super::headline::Headline;
use super::{Axis, Period};
use crate::doc::{CensusFact, Common};
use crate::doc::{CountBy, Question};
use crate::questions::ARRIVAL_SPREAD;

// The tokens of docs/spec/web.md#stats-index.
/// The group of a question on a page. An open list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Published,
    Keys,
    Relays,
    Spread,
    Removal,
}

/// The name of the page and the document `stats.summary`, which is no question of the list.
pub const SUMMARY_ASKS: &str = "How did the main numbers change?";

// docs/spec/api.md#denominators.
/// Which events a count takes. The sentence of the question says the same word. A closed list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Counted {
    /// Every event that was observed, also when it was later replaced, deleted, vanished or expired.
    Published,
    /// The current versions with no deletion, vanish or expiration mark at the time of the read.
    Standing,
    /// The question counts no events.
    NoEvents,
}

/// One statistics question.
#[derive(Clone, Copy, Debug)]
pub struct StatsQuestion {
    /// The name of its document after `stats.`.
    pub name: &'static str,
    pub theme: Theme,
    pub counted: Counted,
    /// The question in words.
    pub asks: &'static str,
    pub meaning: &'static str,
    /// `None` for a question of a later release.
    pub built: Option<Built>,
}

/// What a reader can ask of a question of this build.
#[derive(Clone, Copy, Debug)]
pub struct Built {
    pub question: Question,
    /// Whose day an item is about.
    pub axis: Axis,
    /// The periods of an item; none for the answer of one insert day, and for one of the last days.
    pub periods: &'static [Period],
    /// The parameters of this question. `as_of`, `limit` and `cursor` go with every one, and `since`, `until` and `month`
    /// with each one that has periods.
    pub params: &'static [Param],
    /// What its counts are read against; `None` for a question that counts what was seen.
    pub denominator: Option<&'static str>,
    /// The views of the same numbers.
    pub views: &'static [&'static str],
    /// The field of an item that stands for the question: `compare` gives its change.
    pub field: Option<&'static str>,
    /// The number of the last ended period that stands for the question, with the arguments of the request whose one item
    /// holds it in `field`.
    pub headline: Option<(Headline, &'static [(&'static str, &'static str)])>,
}

/// A parameter of a question.
#[derive(Clone, Copy, Debug)]
pub struct Param {
    pub name: &'static str,
    /// `None`: with none given the answer is of everything.
    pub default: Option<Value>,
    /// The words that it takes; `None` for a parameter with other values.
    pub values: Option<&'static [&'static str]>,
}

/// The value of a parameter that a request does not give.
#[derive(Clone, Copy, Debug)]
pub enum Value {
    Word(&'static str),
    Count(u64),
    Share(f64),
}

const fn words(
    name: &'static str,
    default: &'static str,
    values: &'static [&'static str],
) -> Param {
    Param {
        name,
        default: Some(Value::Word(default)),
        values: Some(values),
    }
}

/// A filter: with none given the answer is of everything.
const fn any(name: &'static str) -> Param {
    Param {
        name,
        default: None,
        values: None,
    }
}

/// A filter that takes these words.
const fn one_of(name: &'static str, values: &'static [&'static str]) -> Param {
    Param {
        name,
        default: None,
        values: Some(values),
    }
}

/// The words of `CensusFact` and of `Common`.
const FACTS: &[&str] = &{
    let mut words = [""; CensusFact::EVERY.len()];
    let mut i = 0;
    while i < words.len() {
        words[i] = CensusFact::EVERY[i].as_str();
        i += 1;
    }
    words
};
const COMMON: &[&str] = &{
    let mut words = [""; Common::EVERY.len()];
    let mut i = 0;
    while i < words.len() {
        words[i] = Common::EVERY[i].as_str();
        i += 1;
    }
    words
};
const BY: Param = words("by", "kind", &["kind", "nip", "family", "all"]);
const SORT: Param = words("sort", "start", &["start", "events"]);

const fn count(name: &'static str, default: u64) -> Param {
    Param {
        name,
        default: Some(Value::Count(default)),
        values: None,
    }
}

const fn share(name: &'static str, default: f64) -> Param {
    Param {
        name,
        default: Some(Value::Share(default)),
        values: None,
    }
}

/// The covered relays of the month of an item among those that collect read.
const PER_MONTH: Option<&str> = Some("relays_covered of relays_collected, per month");

/// The start values of the content groups (docs/spec/statistics.md#overlap).
pub const GROUP_CONTAINMENT: f64 = 0.99;
pub const GROUP_MIN_SHARED: u64 = 10_000;

/// The start values of the shares of the spot checks and of the author cells (docs/spec/statistics.md#v08).
pub const MIN_ANSWERS: u64 = 20;
pub const AUTHOR_SHARE: f64 = 0.9;
pub const RELAY_SHARE: f64 = 0.1;

/// The start values of the relay reach (docs/spec/statistics.md#relay-reach).
pub const REACH_DAYS: u64 = 30;
pub const MIN_CHECKS: u64 = 5;

/// The questions of this build, in the order of the list.
pub fn built() -> impl Iterator<Item = (&'static StatsQuestion, &'static Built)> {
    QUESTIONS
        .iter()
        .filter_map(|q| Some((q, q.built.as_ref()?)))
}

/// One type for each sentence, with one variant: the sentence is the same in every answer of a release and no other
/// string reads as it.
macro_rules! meanings {
    ($($name:ident = $question:literal, $theme:ident, $counted:ident, $asks:expr, $text:literal, $built:expr;)*) => {
        $(
            /// The value of `meaning`: the sentence that says what the numbers count, on which axis and among what.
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
                Sentence,
            }
        )*

        /// Every statistics question that has a document.
        pub const QUESTIONS: &[StatsQuestion] = &[$(StatsQuestion {
            name: $question,
            theme: Theme::$theme,
            counted: Counted::$counted,
            asks: $asks,
            meaning: $text,
            built: $built,
        },)*];
    };
}

meanings! {
    EventsMeaning = "events", Published, Published, "How many events were published?",
        "Published events by kind, NIP or family, or all together, and by the day or month that their author wrote in them, among the events that this installation stored.",
        Some(Built {
            question: Question::Events,
            axis: Axis::CreatedAt,
            periods: &[Period::Day, Period::Month],
            params: &[BY, any("family"), any("kinds"), words("period", "day", &["day", "month"]), SORT],
            denominator: PER_MONTH,
            views: &["bb.kind_day", "bb.coverage_month"],
            field: Some("events"),
            headline: Some((Headline::EventsMonth, &[("by", "all"), ("period", "month")])),
        });
    CitedMeaning = "cited", Published, Published, "Which events were cited the most?",
        "The most cited events of one insert day: how many different authors, the author of the event left out, referred to each one in the published events that reached this installation on that day. An author is a key, and one person can hold many.",
        Some(Built {
            question: Question::Cited,
            axis: Axis::InsertDay,
            periods: &[],
            params: &[
                words("reference", "any", &["any", "reply", "quote", "reaction", "repost", "zap"]),
                Param { name: "only", default: None, values: Some(&["stored"]) },
            ],
            denominator: None,
            views: &["bb.cited_day"],
            field: None,
            headline: None,
        });
    ZapsMeaning = "zaps", Published, Published, "How much money do zap receipts claim?",
        "\"Receipt amounts (unverified)\": the amounts that published kind 9735 zap receipts state, per month and, when asked, per receiver, zapped event or stated sender. A receipt is a claim of its publisher.",
        Some(Built {
            question: Question::Zaps,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[one_of("target_type", &["p", "e", "P"]), any("target")],
            denominator: None,
            views: &["bb.zap_month", "bb.zap_signer_month"],
            field: None,
            headline: None,
        });
    AuthorsMeaning = "authors", Keys, Published, "How many keys published?",
        "Authors with a published event in a day, week or month, by the date that they wrote in it, among the authors that this installation stored; a key with only events of the kinds that one-time keys sign is no author.",
        Some(Built {
            question: Question::Authors,
            axis: Axis::CreatedAt,
            periods: &[Period::Day, Period::Week, Period::Month],
            params: &[words("period", "day", &["day", "week", "month"])],
            denominator: PER_MONTH,
            views: &["bb.active_authors", "bb.author_dist", "bb.coverage_month"],
            field: Some("authors"),
            headline: Some((Headline::AuthorsMonth, &[("period", "month")])),
        });
    AuthorVolumeMeaning = "author_volume", Keys, Published, "Who writes the most: a few keys or many?",
        "Authors with a published event of a kind, a NIP or a family in a month, by the date that they wrote in it, and how those events are spread over them, among the events that this installation stored; an author counts once in each group, and the kinds that one-time keys sign are left out.",
        Some(Built {
            question: Question::AuthorVolume,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[BY, any("family"), any("kinds"), SORT],
            denominator: PER_MONTH,
            views: &["bb.author_volume_month", "bb.coverage_month"],
            field: Some("authors"),
            headline: Some((Headline::AuthorsNoteMonth, &[("kinds", "1")])),
        });
    RelayMeaning = "relay", Relays, Published, "What was seen on one relay?",
        "One relay, by the published events that this installation saw on it.",
        Some(Built {
            question: Question::Relay,
            axis: Axis::CreatedAt,
            periods: &[Period::Day, Period::Month],
            params: &[any("relay")],
            denominator: None,
            views: &["bb.relay_day(relay)", "bb.relay_kind_month(relay)", "bb.seen_on_no_other", "bb.overlap", "bb.coverage_month"],
            field: None,
            headline: None,
        });
    RelayReachMeaning = "relay_reach", Relays, NoEvents, "Which relays answer, and how fast?",
        "Two numbers per relay, each from this installation and never combined into one score: the part of the measured time in which it could be reached, and the median time of its answers.",
        Some(Built {
            question: Question::RelayReach,
            axis: Axis::CensusDay,
            periods: &[],
            params: &[any("relay"), any("network"), count("days", REACH_DAYS), count("min_checks", MIN_CHECKS)],
            denominator: Some("reachable_s + unreachable_s, per relay"),
            views: &["bb.relay_reach(days)"],
            field: None,
            headline: None,
        });
    RelayCensusMeaning = "relay_census", Relays, NoEvents, "How many relays answer each day?",
        "Relays per ended day of the census: those that answered a check of this installation, or every one that it knew, together or by each value of one fact, such as the software that they state. A relay can have several values of a fact, or none.",
        Some(Built {
            question: Question::RelayCensus,
            axis: Axis::CensusDay,
            periods: &[Period::Day],
            params: &[words("by", "all", FACTS), words("scope", "answered", &["answered", "known"])],
            denominator: Some("counted, per day and fact"),
            views: &["bb.relay_census_day"],
            field: None,
            headline: None,
        });
    ReplicationMeaning = "replication", Spread, Published, "How many notes are on one relay only?",
        "Published events by kind and by the month that their author wrote in them, by the number of relays on which this installation saw each one at any time; counted at the last audit, by the number of these relays less those where an audit found it gone; counted by content group, by the number of distinct content groups of these relays.",
        Some(Built {
            question: Question::Replication(CountBy::SeenAtAnyTime),
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[words("count_by", "seen_at_any_time", &["seen_at_any_time", "held_at_last_audit", "content_groups"]), any("kinds")],
            denominator: Some("relays_covered of relays_collected, per month and kind"),
            views: &["bb.replication", "bb.replication_month", "bb.replication_summary", "bb.coverage_month"],
            field: Some("one_relay_share"),
            headline: Some((Headline::OneRelayShare, &[("kinds", "1")])),
        });
    OverlapMeaning = "overlap", Spread, Published, "Which relays hold the same events?",
        "Pairs of relays by the published events that this installation saw on both, by the month that their author wrote in them.",
        Some(Built {
            question: Question::Overlap,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("relay"), any("relay_a"), any("relay_b"), any("largest"), share("group_containment", GROUP_CONTAINMENT), count("group_min_shared", GROUP_MIN_SHARED), SORT],
            denominator: None,
            views: &["bb.overlap"],
            field: None,
            headline: None,
        });
    OneGroupMeaning = "one_group", Spread, Published, "How many events depend on one host?",
        "Published events whose every relay, among those on which this installation saw them, has one host, address, network, country, operator or software in common, by the month that their author wrote in them. Another relay can hold them too.",
        Some(Built {
            question: Question::OneGroup,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[one_of("by", COMMON)],
            denominator: PER_MONTH,
            views: &["bb.holder_month", "bb.coverage_month"],
            field: None,
            headline: None,
        });
    DelayMeaning = "delay", Spread, Published, "How fast do events arrive here?",
        "Published events by kind and by the month that their author wrote in them, by the time from that date to their first live arrival at this installation, by the clock of its host, also while that clock was wrong.",
        Some(Built {
            question: Question::Delay,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("kinds")],
            denominator: Some("events_live of events, per month and kind"),
            views: &["bb.delay_first", "bb.delay_summary", "bb.kind_day"],
            field: None,
            headline: None,
        });
    ArrivalSpreadMeaning = "arrival_spread", Spread, Published, ARRIVAL_SPREAD.asks,
        "\"Arrival spread across relays\": for one published event, the time between its first and its last live arrival here from distinct relays, within 7 days of the first one, by the clock of this host.",
        Some(Built {
            question: Question::ArrivalSpread,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("kinds"), words("sort", "newest", &["newest", "events"])],
            denominator: Some("events, per month, kind and band of relays"),
            views: &["bb.arrival_spread"],
            field: None,
            headline: None,
        });
    DeletionsMeaning = "deletions", Removal, Published, "How many deletions do authors ask for?",
        "Published deletion and vanish requests by the month that their author wrote in them, among the events that this installation stored.",
        Some(Built {
            question: Question::Deletions,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[],
            denominator: PER_MONTH,
            views: &["bb.kind_day", "bb.deletion", "bb.current", "bb.coverage_month"],
            field: Some("requests"),
            headline: None,
        });
    DeletionComplianceMeaning = "deletion_compliance", Removal, Published, "Do relays remove what authors delete?",
        "What each relay did with the published events that a deletion request of their author names, when it held them as the request reached it.",
        Some(Built {
            question: Question::DeletionCompliance,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("relay"), any("kinds"), SORT],
            denominator: Some("told, per month, relay and kind"),
            views: &["bb.deletion_compliance"],
            field: None,
            headline: None,
        });
    SpotChecksMeaning = "spot_checks", Removal, NoEvents, "Do relays give the events that they list?",
        "\"Answers to id checks\": what a relay did when this installation asked it for one event by its id.",
        Some(Built {
            question: Question::SpotChecks,
            axis: Axis::AskedAt,
            periods: &[Period::Month],
            params: &[any("relay"), count("min_answers", MIN_ANSWERS), words("sort", "not_served_share", &["not_served_share", "served_share", "relay"])],
            denominator: Some("served + not_served, per relay, month and claim"),
            views: &["bb.id_checks"],
            field: None,
            headline: None,
        });
    SelectiveAbsenceMeaning = "selective_absence", Removal, Standing, "Whose events are missing on a relay?",
        "\"Author-selective absence\": standing events that a relay was expected to hold and does not, by relay and kind, and the authors whose events are missing on a relay that keeps those of others.",
        Some(Built {
            question: Question::SelectiveAbsence,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("relay"), any("kinds"), share("author_share", AUTHOR_SHARE), share("relay_share", RELAY_SHARE), SORT],
            denominator: Some("expected, per month, relay and kind"),
            views: &["bb.selective_absence", "bb.selective_absence_author"],
            field: None,
            headline: None,
        });
    NoHolderLeftMeaning = "no_holder_left", Removal, Published, "How many events are gone from every relay they were seen on?",
        "\"No audited holder still has it\": published events whose copy is gone from every relay that this installation saw holding them, each audited after it was seen there. Other relays may still hold them.",
        Some(Built {
            question: Question::NoHolderLeft,
            axis: Axis::CreatedAt,
            periods: &[Period::Month],
            params: &[any("kinds")],
            denominator: Some("events, per month and kind"),
            views: &["bb.no_holder_left"],
            field: None,
            headline: None,
        });
}
