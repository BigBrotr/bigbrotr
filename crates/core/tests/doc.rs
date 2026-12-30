//! Property: each document type of `core::doc` is the document of docs/spec/api.md: the example of api.md, copied to
//! `tests/golden/<name>-1.json` (written from the columns of api.md for a document with no example there: the v0.8
//! analytics, the relay reach, the zap receipts and the run of the rank), reads into the type and is written back with
//! the same keys, values and key order, and it is valid under the schema that schemars generates from the type;
//! `format` is the first key; the presence counts add up; a value with no source is `null`.
//! Source of truth: the examples in the text of the specification (the golden files, and the examples read from
//! api.md and cli.md here), and JSON Schema 2020-12 as `schema::validate` implements it, independent of schemars.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../bigbrotr/tests/common/schema.rs"]
mod schema;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::time::Duration;

use bigbrotr_core::doc::{
    AnnouncedAnswers, ArrivalSpread, ArrivalSpreadDoc, AuthorCell, AuthorDoc, AuthorVolumeDoc,
    AuthorsDoc, CensusFact, CensusScope, CheckItem, CheckStatus, CheckType, ChecksDoc, Citation,
    Cited, CitedDoc, ClaimedAbsentAnswers, CollectRelays, Complete, CountBy, CountDoc, CountError,
    Counted, CoverageDoc, Cut, DOCUMENTS, Delay, DelayBounds, DelayBucket, DeletionCompliance,
    DeletionComplianceDoc, DeletionsDoc, Denominator, EventDoc, EventRelay, EventRelaysDoc,
    EventsDoc, GoneByCause, HistoryReach, HistoryState, IndexDoc, KBand, KindItem, KindsDoc, Late,
    Limited, LimitedRounds, MetaDoc, MonthRelayCounts, MonthRelays, MonthRow, Network,
    Nip11VersionDoc, Nip11VersionsDoc, Nip85Surface, NoHolderLeft, NoHolderLeftDoc, NoLiveRelays,
    NoParams, NotRecorded, OneGroup, OneGroupDoc, OverlapDoc, Pace, PaceFields, Page, Phases,
    Presence, PresenceCounts, ProblemDoc, ProblemField, ProblemType, Proof, QUESTIONS, Question,
    RankDoc, RankEstimateDoc, RankState, RankSurface, RelayCensusDoc, RelayCensusParams,
    RelayCountsDoc, RelayDoc, RelayReachDoc, RelayReachParams, RelaysDoc, RemovalCause, Removals,
    ReplicationDoc, ReplicationNumbers, ResolveDoc, SearchSurface, SelectiveAbsence,
    SelectiveAbsenceDoc, SelectiveAbsenceParams, SessionsDoc, Source, SpotChecksDoc,
    SpotChecksParams, SpreadBucket, StatedLimit, StatsDelayDoc, StatsEventsDoc, StatsIndexDoc,
    StatsPage, StatsRelayDoc, StatsSummaryDoc, StatusDoc, StatusHoursDoc, Theme, UnknownByReason,
    WriteRelayCounts, WriteRelays, ZapsDoc, keys, kinds_named, kinds_of_registry, params_slot,
    quoted,
};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::nip19;
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::rank::{WALKS, scale};
use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::retry;
use bigbrotr_core::{Kind, Level};
use proptest::prelude::*;
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use schema::validate;

fn golden_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden(name: &str) -> String {
    let path = golden_dir().join(format!("{name}-1.json"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A JSON value that keeps the order of the keys of each object, so two texts compare key order too.
#[derive(Debug, PartialEq)]
enum Ordered {
    Leaf(Value),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Ordered, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Leaf(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element()? {
                    out.push(v);
                }
                Ok(Ordered::Array(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    out.push(entry);
                }
                Ok(Ordered::Object(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// The text read into `T` and written back, on one line or as `serde_json` prints it pretty.
fn through<T: DeserializeOwned + Serialize>(
    text: &str,
    pretty: bool,
) -> Result<String, serde_json::Error> {
    let doc = serde_json::from_str::<T>(text)?;
    if pretty {
        serde_json::to_string_pretty(&doc)
    } else {
        serde_json::to_string(&doc)
    }
}

/// The text of a document read into the type of `name` and written back on one line.
fn round_trip(name: &str, text: &str) -> Result<String, serde_json::Error> {
    printed(name, text, false)
}

/// The text of a document read into the type of `name` and written back.
fn printed(name: &str, text: &str, pretty: bool) -> Result<String, serde_json::Error> {
    match name {
        "status" => through::<StatusDoc>(text, pretty),
        "status.hours" => through::<StatusHoursDoc>(text, pretty),
        "meta" => through::<MetaDoc>(text, pretty),
        "event" => through::<EventDoc>(text, pretty),
        "event_relays" => through::<EventRelaysDoc>(text, pretty),
        "relays" => through::<RelaysDoc>(text, pretty),
        "relay" => through::<RelayDoc>(text, pretty),
        "sessions" => through::<SessionsDoc>(text, pretty),
        "checks" => through::<ChecksDoc>(text, pretty),
        "relay_counts" => through::<RelayCountsDoc>(text, pretty),
        "index" => through::<IndexDoc>(text, pretty),
        "resolve" => through::<ResolveDoc>(text, pretty),
        "nip11" => through::<Nip11VersionsDoc>(text, pretty),
        "nip11_doc" => through::<Nip11VersionDoc>(text, pretty),
        "problem" => through::<ProblemDoc>(text, pretty),
        "events" => through::<EventsDoc>(text, pretty),
        "count" => through::<CountDoc>(text, pretty),
        "author" => through::<AuthorDoc>(text, pretty),
        "coverage" => through::<CoverageDoc>(text, pretty),
        "stats" => through::<StatsIndexDoc>(text, pretty),
        "stats.summary" => through::<StatsSummaryDoc>(text, pretty),
        "stats.events" => through::<StatsEventsDoc>(text, pretty),
        "stats.replication" => through::<ReplicationDoc>(text, pretty),
        "stats.authors" => through::<AuthorsDoc>(text, pretty),
        "stats.author_volume" => through::<AuthorVolumeDoc>(text, pretty),
        "kinds" => through::<KindsDoc>(text, pretty),
        "stats.cited" => through::<CitedDoc>(text, pretty),
        "stats.delay" => through::<StatsDelayDoc>(text, pretty),
        "stats.deletions" => through::<DeletionsDoc>(text, pretty),
        "stats.overlap" => through::<OverlapDoc>(text, pretty),
        "stats.relay" => through::<StatsRelayDoc>(text, pretty),
        "stats.arrival_spread" => through::<ArrivalSpreadDoc>(text, pretty),
        "stats.spot_checks" => through::<SpotChecksDoc>(text, pretty),
        "stats.deletion_compliance" => through::<DeletionComplianceDoc>(text, pretty),
        "stats.no_holder_left" => through::<NoHolderLeftDoc>(text, pretty),
        "stats.selective_absence" => through::<SelectiveAbsenceDoc>(text, pretty),
        "stats.relay_reach" => through::<RelayReachDoc>(text, pretty),
        "stats.relay_census" => through::<RelayCensusDoc>(text, pretty),
        "stats.one_group" => through::<OneGroupDoc>(text, pretty),
        "stats.zaps" => through::<ZapsDoc>(text, pretty),
        "rank" => through::<RankDoc>(text, pretty),
        "rank_estimate" => through::<RankEstimateDoc>(text, pretty),
        other => panic!("{other}: a document of core::doc with no round trip in this test"),
    }
}

fn schema_errors(name: &str, value: &Value) -> Vec<String> {
    let doc = DOCUMENTS.iter().find(|d| d.name == name).unwrap();
    let schema = (doc.schema)().to_value();
    let mut errors = Vec::new();
    validate(&schema, &schema, value, name, &mut errors);
    errors
}

#[test]
fn golden_examples_validate() {
    let names: BTreeSet<&str> = DOCUMENTS.iter().map(|d| d.name).collect();
    let files: BTreeSet<String> = std::fs::read_dir(golden_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let wanted: BTreeSet<String> = names.iter().map(|n| format!("{n}-1.json")).collect();
    assert_eq!(files, wanted, "one golden file per document of core::doc");

    for name in &names {
        let text = golden(name);
        let back = round_trip(name, &text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let golden_ordered: Ordered = serde_json::from_str(&text).unwrap();
        let back_ordered: Ordered = serde_json::from_str(&back).unwrap();
        assert_eq!(
            back_ordered, golden_ordered,
            "{name}: keys, values and order"
        );

        // The same bytes: the golden files are written as `serde_json` prints a document pretty.
        let again = printed(name, &text, true).unwrap();
        assert!(
            again + "\n" == text,
            "{name}: parse then print changed the bytes"
        );

        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(schema_errors(name, &value), Vec::<String>::new(), "{name}");
    }

    // The status of a removal that `keep` announced: the words of the maintain line of api.md#res-status, "keep
    // removes 2025-06 in 23 h (keep = 18 months)", as the object `{"month", "at_ms", "keep"}`.
    let mut status: Value = serde_json::from_str(&golden("status")).unwrap();
    let announced =
        json!({ "month": "2025-06", "at_ms": 1_810_194_843_000_i64, "keep": "18 months" });
    status["roles"]["maintain"]["keep"] = announced.clone();
    let back: Value =
        serde_json::from_str(&round_trip("status", &status.to_string()).unwrap()).unwrap();
    assert_eq!(back["roles"]["maintain"]["keep"], announced);
    assert_eq!(schema_errors("status", &status), Vec::<String>::new());
    for key in ["month", "at_ms", "keep"] {
        let mut without = status.clone();
        without["roles"]["maintain"]["keep"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(round_trip("status", &without.to_string()).is_err(), "{key}");
        assert!(!schema_errors("status", &without).is_empty(), "{key}");
    }

    // The check finds a wrong value, a wrong type, a missing key and a value outside an enum.
    let mut bad: Value = serde_json::from_str(&golden("event")).unwrap();
    bad["event"]["kind"] = json!(70_000);
    bad["level"] = json!("partial");
    bad["presence"]["relays"] = json!("1482");
    bad.as_object_mut().unwrap().remove("insert_day");
    let found = schema_errors("event", &bad);
    for at in [
        "event.event.kind",
        "event.level",
        "event.presence:",
        "no key \"insert_day\"",
    ] {
        assert!(found.iter().any(|e| e.contains(at)), "{at}: {found:#?}");
    }
    // A key order other than api.md's is a difference.
    let swapped = text_with_swapped_keys(&golden("event"));
    assert_ne!(
        serde_json::from_str::<Ordered>(&swapped).unwrap(),
        serde_json::from_str::<Ordered>(&golden("event")).unwrap()
    );
}

/// The golden event with its keys `level` and `verified` in the other order.
fn text_with_swapped_keys(text: &str) -> String {
    let ordered: Ordered = serde_json::from_str(text).unwrap();
    let Ordered::Object(entries) = ordered else {
        panic!("not an object")
    };
    let value: Value = serde_json::from_str(text).unwrap();
    let mut names: Vec<String> = entries.into_iter().map(|(k, _)| k).collect();
    let i = names.iter().position(|k| k == "level").unwrap();
    names.swap(i, i + 1);
    let mut out = String::from("{");
    for (n, key) in names.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        out.push_str(&format!("{}:{}", json!(key), value[key]));
    }
    out.push('}');
    out
}

#[test]
fn format_is_first_key() {
    for doc in DOCUMENTS {
        let format = format!("bigbrotr.{}/{}", doc.name, doc.major);
        let text = round_trip(doc.name, &golden(doc.name)).unwrap();
        assert!(
            text.starts_with(&format!("{{\"format\":\"{format}\",")),
            "{}: {text}",
            doc.name
        );

        let schema = (doc.schema)().to_value();
        assert_eq!(schema["required"][0], "format", "{}", doc.name);
        let pointer = schema["properties"]["format"]["$ref"].as_str().unwrap();
        let def = schema.pointer(pointer.strip_prefix('#').unwrap()).unwrap();
        assert_eq!(def["enum"], json!([format]), "{}", doc.name);

        // No other string reads as the document.
        let mut other: Value = serde_json::from_str(&golden(doc.name)).unwrap();
        other["format"] = json!(format!("bigbrotr.{}/{}", doc.name, doc.major + 1));
        assert!(
            round_trip(doc.name, &other.to_string()).is_err(),
            "{}",
            doc.name
        );
    }
    let mut names: Vec<&str> = DOCUMENTS.iter().map(|d| d.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), DOCUMENTS.len(), "one entry per name");
}

/// The golden `name` with the key `new` of the object at `parent` under its earlier name `old`: the new key is in the
/// golden document, and the document with the earlier key fails its schema.
fn earlier_name_fails(name: &str, parent: &str, new: &str, old: &str) {
    let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
    let object = doc
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .unwrap_or_else(|| panic!("{name}{parent}: no object"));
    let value = object
        .remove(new)
        .unwrap_or_else(|| panic!("{name}{parent}: no key {new}"));
    assert!(object.insert(old.to_owned(), value).is_none());
    let errors = schema_errors(name, &doc);
    assert!(
        errors
            .iter()
            .any(|e| e.ends_with(&format!("no key \"{new}\"")) || e.contains("branches of")),
        "{name}{parent}/{old}: {errors:?}"
    );
}

/// The documents of the event, the relays and their pages.
const V03_DOCUMENTS: [&str; 5] = ["event", "relays", "relay", "sessions", "checks"];

/// Property: the documents of the event and of the relays have the names of the vocabulary: each golden document
/// reads and writes back unchanged with them, and with a key of before it fails its schema; the schema names its
/// document in `$id`, and refuses an id, a public key or a signature that is not lower-case hex of its length.
/// Source of truth: the tables of docs/spec/README.md#vocabulary, whose names and refused names are written here by
/// hand.
#[test]
fn names_of_the_vocabulary() {
    for name in V03_DOCUMENTS {
        reads_back(name, &golden(name));
        let doc = DOCUMENTS.iter().find(|d| d.name == name).unwrap();
        assert_eq!(
            (doc.schema)().to_value()["$id"],
            json!(format!("bigbrotr.{name}/1"))
        );
    }
    for (name, parent, new, old) in [
        ("event", "", "insert_day", "ins"),
        ("event", "/marks", "deletion_requested", "deleted"),
        ("event", "/marks", "vanish_requested", "vanished"),
        ("event", "/presence", "gone", "stopped"),
        ("event", "/presence", "gone_by_cause", "stopped_by_cause"),
        ("event_relays", "/presence", "gone", "stopped"),
        ("event_relays", "/items/0/transitions/0", "change", "state"),
        ("event", "/links", "relays", "sightings"),
        ("relays", "/items/0", "open_p50_ms", "open_ms_p50"),
        ("relays", "/items/0", "seen_on_no_other", "seen_only_here"),
        (
            "relays",
            "/items/0/seen_on_no_other",
            "weighted_share",
            "weighted_ratio",
        ),
        ("relays", "/items/0/history", "t_from", "from"),
        ("relays", "/items/0/history", "uncovered_s", "covered_share"),
        ("relay", "", "received", "copies"),
        ("relay", "/received", "last_24h", "d1"),
        ("relay", "/received/announced", "last_24h", "d1"),
        ("relay", "/refused", "last", "window"),
        ("relay", "/limited", "last", "window"),
        ("relay", "/latency", "last", "window"),
        ("relay", "/open_success", "last", "window"),
        ("relay", "/latency", "open_p50_ms", "open_ms_p50"),
        ("relay", "/latency", "read_p50_ms", "read_ms_p50"),
        ("relay", "/health_days/0", "open_p50_ms", "open_ms_p50"),
        ("relay", "/health_days/0", "read_p50_ms", "read_ms_p50"),
        ("relay", "/collection", "seen_on_no_other", "seen_only_here"),
        ("relay", "/collection/history", "t_from", "from"),
    ] {
        earlier_name_fails(name, parent, new, old);
    }

    let event: Value = serde_json::from_str(&golden("event")).unwrap();
    for key in ["id", "pubkey", "sig"] {
        let good = event["event"][key].as_str().unwrap();
        for bad in [
            good.to_uppercase(),
            good[1..].to_owned(),
            format!("{good}0"),
            String::new(),
        ] {
            let mut doc = event.clone();
            doc["event"][key] = json!(bad);
            assert_eq!(schema_errors("event", &doc).len(), 1, "{key} {bad}");
        }
    }
}

/// The documents of the events, the counts, the authors, the kinds and the coverage, every statistic, and their list.
fn v04_documents() -> Vec<&'static str> {
    let names: Vec<&str> = DOCUMENTS
        .iter()
        .map(|d| d.name)
        .filter(|n| {
            ["events", "count", "author", "coverage", "kinds", "stats"].contains(n)
                || n.starts_with("stats.")
        })
        .collect();
    assert_eq!(names.len(), 25, "{names:?}");
    names
}

/// Property: the documents of v0.4 have the names of the vocabulary: each golden document reads and writes back
/// unchanged with them, its schema names it in `$id`, and with a key of before it fails its schema. A schema takes a
/// key that it does not know (docs/spec/api.md#versioning), so `as_of_ms` and `period`, which left with nothing in
/// their place, are in no schema of a statistic, and a document that has one does not get it back.
/// Source of truth: the tables of docs/spec/README.md#vocabulary, whose names and refused names are written here by
/// hand.
#[test]
fn v04_names_of_the_vocabulary() {
    for name in v04_documents() {
        reads_back(name, &golden(name));
        let schema = (DOCUMENTS.iter().find(|d| d.name == name).unwrap().schema)().to_value();
        assert_eq!(schema["$id"], json!(format!("bigbrotr.{name}/1")));
        if !name.starts_with("stats.") {
            continue;
        }
        earlier_name_fails(name, "/cut", "as_of", "ins_max");
        assert!(schema["properties"].get("as_of_ms").is_none(), "{name}");
        let mut earlier: Value = serde_json::from_str(&golden(name)).unwrap();
        earlier["as_of_ms"] = json!(1_796_812_937_104_i64);
        let back = round_trip(name, &earlier.to_string()).unwrap();
        assert!(!back.contains("as_of_ms"), "{name}");
    }
    for (name, parent, new, old) in [
        ("author", "/relay_list/0", "relay", "url"),
        ("author", "/relay_list/0", "seen", "seen_90d"),
        ("author", "/relay_list/0", "expected", "expected_90d"),
        ("author", "/relay_list/0", "share", "share_90d"),
        ("author", "/found_on/0", "relay", "url"),
        ("author", "/counts", "notes", "posts"),
        ("coverage", "/items/0", "weighted_share", "weighted_ratio"),
        (
            "stats.replication",
            "/items/0/buckets/0",
            "relays_min",
            "relays_from",
        ),
        (
            "stats.replication",
            "/items/0/buckets/0",
            "relays_max",
            "relays_to",
        ),
        ("stats.deletions", "/targets", "coordinate", "address"),
        (
            "stats.deletions",
            "/marked",
            "deletion_requested_by_id",
            "deleted_by_id",
        ),
        (
            "stats.deletions",
            "/marked",
            "deletion_requested_by_coordinate",
            "deleted_by_address",
        ),
        ("stats.deletions", "/marked", "vanish_requested", "vanished"),
        ("stats.relay", "", "seen_on_no_other", "seen_only_here"),
        ("stats.arrival_spread", "/items/1/p50_ms", "from_ms", "from"),
        ("stats.arrival_spread", "/items/1/max_ms", "to_ms", "to"),
        (
            "stats.spot_checks",
            "/items/0/announced",
            "not_served_share",
            "not_served_rate",
        ),
        (
            "stats.spot_checks",
            "/items/0/claimed_absent",
            "served_share",
            "served_rate",
        ),
        (
            "stats.relay_reach",
            "/items/0",
            "reachable_share",
            "availability",
        ),
        ("stats.zaps", "/items/0", "p50_msat", "msat_median"),
        (
            "relays",
            "/items/0/reach",
            "reachable_share",
            "availability",
        ),
        ("relays", "/items/0/reach", "measured_s", "judged_s"),
    ] {
        earlier_name_fails(name, parent, new, old);
    }
    // The document of before: the event fields beside `level` and `marks`, the path in the words of `basis`, the
    // period in each item.
    let mut events: Value = serde_json::from_str(&golden("events")).unwrap();
    let Value::Object(event) = events["items"][0]["event"].take() else {
        panic!("an event is an object")
    };
    let item = events["items"][0].as_object_mut().unwrap();
    item.remove("event");
    item.extend(event);
    assert!(!schema_errors("events", &events).is_empty());
    assert!(round_trip("events", &events.to_string()).is_err());
    let mut count: Value = serde_json::from_str(&golden("count")).unwrap();
    for basis in ["distinct ids, tags path", "stats.events", "distinct ids"] {
        count["basis"] = json!(basis);
        assert!(!schema_errors("count", &count).is_empty(), "{basis}");
        assert!(round_trip("count", &count.to_string()).is_err(), "{basis}");
    }
    for name in ["stats.events", "stats.authors"] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        assert!(doc["params"]["period"].is_string(), "{name}");
        for item in doc["items"].as_array().unwrap() {
            assert!(item["start"].is_string(), "{name}");
            assert!(item.get("period").is_none(), "{name}");
        }
        let mut other = doc.clone();
        other["params"]["period"] = json!("year");
        assert!(!schema_errors(name, &other).is_empty(), "{name}");
        assert!(round_trip(name, &other.to_string()).is_err(), "{name}");
    }
    // The questions have one name: no document of before is left.
    for old in ["stats.active_authors", "stats.id_checks"] {
        assert!(DOCUMENTS.iter().all(|d| d.name != old), "{old}");
    }
}

/// The questions whose items have no period.
const NO_RANGE: [&str; 2] = ["cited", "relay_reach"];

/// Property: every statistics document has its keys in the one order of docs/spec/api.md#res-stats: `meaning` and
/// `params` after `format`, the fields of the question before its `items`, `kept` on the questions that read a table of
/// the monthly job and on no other, no `as_of_ms`. Source of truth: the order and the fields of each question, written here by hand from
/// that section.
#[test]
fn statistics_keys_in_order() {
    let covered = [
        "events",
        "replication",
        "authors",
        "author_volume",
        "one_group",
        "deletions",
    ];
    let of_kinds = [
        "events",
        "replication",
        "author_volume",
        "delay",
        "deletions",
    ];
    let with_left_out = ["replication", "author_volume"];
    let monthly = [
        "one_group",
        "replication",
        "author_volume",
        "overlap",
        "relay",
        "deletion_compliance",
        "no_holder_left",
        "selective_absence",
    ];
    let fields: BTreeMap<&str, &[&str]> = BTreeMap::from([
        ("replication", &["count_by", "not_recorded"][..]),
        ("authors", &["one_time_keys"]),
        ("arrival_spread", &["first_day"]),
        ("cited", &["ranking"]),
        ("delay", &["not_recorded"]),
        ("deletions", &["targets", "marked"]),
        ("summary", &["changes", "unknown_names"]),
        ("overlap", &["groups", "not_stored", "not_recorded"]),
        (
            "relay",
            &[
                "relay",
                "since",
                "days",
                "kinds",
                "seen_on_no_other",
                "arrival_delay",
                "removals",
                "overlap",
                "not_stored",
                "reach",
                "not_recorded",
            ],
        ),
        ("selective_absence", &["authors", "explanations"]),
        ("zaps", &["top10_signer_share", "verified"]),
    ]);
    let mut questions = 0;
    for doc in DOCUMENTS {
        let Some(question) = doc.name.strip_prefix("stats.") else {
            continue;
        };
        questions += 1;
        let mut want = vec!["format", "meaning", "params"];
        want.extend((!NO_RANGE.contains(&question)).then_some("range"));
        want.extend(fields.get(question).copied().unwrap_or_default());
        if question != "relay" {
            want.push("items");
        }
        want.extend(of_kinds.contains(&question).then_some("skipped_kinds"));
        want.extend(
            with_left_out
                .contains(&question)
                .then_some("left_out_kinds"),
        );
        if covered.contains(&question) {
            want.push("coverage");
        }
        want.extend(["missing", "complete_to", "rebuilding", "failed"]);
        if monthly.contains(&question) {
            want.push("kept");
        }
        want.extend(["cut", "cite"]);
        if question != "relay" {
            want.push("next");
        }
        want.extend(["plan", "cost", "links"]);
        let printed = printed(doc.name, &golden(doc.name), true).unwrap();
        assert_eq!(keys_in_order(&printed), want, "{}", doc.name);
        // The schema has the same keys, each required, a null is written; and no other.
        let schema = (doc.schema)().to_value();
        let keys: BTreeSet<&str> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let written: BTreeSet<&str> = want.iter().copied().collect();
        assert_eq!(keys, written, "{}", doc.name);
        let required: BTreeSet<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(required, written, "{}", doc.name);
    }
    assert_eq!(questions, 19);

    // A month that a removal kept has its day and its note; a document with none says `[]`, not `null`.
    let doc: Value = serde_json::from_str(&golden("stats.no_holder_left")).unwrap();
    let kept = &doc["kept"][0];
    assert_eq!(
        kept["note"],
        json!(format!(
            "computed on {}, before the removal of its source",
            kept["as_of"].as_str().unwrap()
        ))
    );
    for name in [
        "stats.replication",
        "stats.overlap",
        "stats.relay",
        "stats.deletion_compliance",
        "stats.selective_absence",
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        assert_eq!(doc["kept"], json!([]), "{name}");
        let mut null = doc.clone();
        null["kept"] = Value::Null;
        assert!(!schema_errors(name, &null).is_empty(), "{name}");
        assert!(round_trip(name, &null.to_string()).is_err(), "{name}");
    }
}

/// Whether the schema `node` takes `null`.
fn nullable(root: &Value, node: &Value) -> bool {
    let mut errors = Vec::new();
    validate(root, node, &Value::Null, "", &mut errors);
    errors.is_empty()
}

/// The keys that a request asks for (`with=relays`, `by`, `compare`, `sort=events`), each with its type: absent when it does not, and `null` when
/// it does and there is no value or it is not known.
const ASKED: [&str; 14] = [
    "AuthorVolume.change",
    "AuthorVolume.compared",
    "EventItem.relays",
    "EventsPerPeriod.change",
    "EventsPerPeriod.compared",
    "EventsPerPeriod.disk_bytes",
    "EventsPerPeriod.name",
    "EventsPerPeriod.nip",
    "EventsThen.disk_bytes",
    "AuthorVolume.name",
    "AuthorVolume.nip",
    "Replication.change",
    "Replication.compared",
    "RelayItem.events",
];

/// The optional keys of the objects of the schema of `name`, each as `<type>.<key>`; every key that takes `null` is
/// required, but for those of `copied`, the types that hold the keys of another party's document, and `ASKED`.
fn optional_keys(name: &str, copied: &[&str]) -> BTreeSet<String> {
    let doc = DOCUMENTS.iter().find(|d| d.name == name).unwrap();
    let root = (doc.schema)().to_value();
    let mut optional = BTreeSet::new();
    let mut objects = vec![(String::new(), &root)];
    if let Some(defs) = root["$defs"].as_object() {
        objects.extend(defs.iter().map(|(k, v)| (k.clone(), v)));
    }
    for (of, object) in objects {
        let variants = ["oneOf", "anyOf"].map(|w| object[w].as_array());
        for form in variants.into_iter().flatten().flatten().chain([object]) {
            let Some(properties) = form["properties"].as_object() else {
                continue;
            };
            let required = form["required"].as_array().cloned().unwrap_or_default();
            for (key, node) in properties {
                if !required.contains(&json!(key)) {
                    assert!(
                        copied.contains(&of.as_str())
                            || ASKED.contains(&format!("{of}.{key}").as_str())
                            || !nullable(&root, node),
                        "{name}: {of}.{key} takes null and is not required"
                    );
                    optional.insert(format!("{of}.{key}"));
                }
            }
        }
    }
    optional
}

/// The names in backquotes of the list of optional keys in the row "Unknown is not zero" of api.md#conventions.
fn optional_keys_of_the_convention() -> Vec<String> {
    let row = section("api.md", "conventions")
        .lines()
        .find(|l| l.starts_with("| Unknown is not zero |"))
        .unwrap()
        .to_owned();
    between(&row, "the schema marks it optional (", ")")
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// Property: in every document of the event, the relays, the counts, the author, the coverage and the statistics a key
/// that can hold `null` is always there, so its schema requires it, and the optional keys are those of the convention: a
/// document without a key that is `null` in it fails its schema.
/// Source of truth: the list of optional keys in api.md#conventions, "Unknown is not zero", parsed here.
#[test]
fn no_value_absent_zero() {
    let convention = optional_keys_of_the_convention();
    // `limitation` and an entry of `retention` hold the keys that the relay states (census.md#nip11-rules).
    let copied = ["Limitation", "RetentionEntry"];
    let compare = ["change", "compare", "compared", "coverage_changed"];
    for (name, mut want) in [
        ("event", vec![]),
        ("relays", vec!["events"]),
        ("relay", vec!["reason", "reason_text"]),
        ("sessions", vec![]),
        ("checks", vec!["reason", "reason_text"]),
        (
            "events",
            vec![
                "arrived_ms",
                "behind_ms",
                "fix",
                "matching_at_most",
                "not_found",
                "relays",
                "restricted",
                "searched_from",
            ],
        ),
        ("count", vec!["by", "complete_to", "cut", "items"]),
        ("author", vec!["checked_from", "rank_state"]),
        ("coverage", vec![]),
        ("kinds", vec![]),
        ("stats", vec![]),
        ("stats.summary", vec![]),
        (
            "stats.events",
            [
                &["disk_bytes", "family", "kind", "name", "nip"],
                &compare[..],
            ]
            .concat(),
        ),
        (
            "stats.author_volume",
            [&["family", "kind", "name", "nip"], &compare[..]].concat(),
        ),
        ("stats.delay", vec![]),
        ("stats.relay_reach", vec!["network"]),
        ("stats.relay_census", vec![]),
        ("stats.one_group", vec!["by"]),
        ("stats.replication", compare.to_vec()),
        ("stats.selective_absence", vec![]),
        ("stats.relay", vec![]),
        ("stats.zaps", vec![]),
    ] {
        let optional = optional_keys(name, &copied);
        let (copies, own): (Vec<&str>, Vec<&str>) = optional
            .iter()
            .map(String::as_str)
            .partition(|k| copied.iter().any(|c| k.starts_with(&format!("{c}."))));
        let own: BTreeSet<&str> = own.iter().map(|k| k.split_once('.').unwrap().1).collect();
        // of the `cut`, which a count and every statistic but the index have
        if name == "count" || name.starts_with("stats.") {
            want.push("canon_old_months");
        }
        want.sort_unstable();
        assert_eq!(own.into_iter().collect::<Vec<_>>(), want, "{name}");
        assert_eq!(
            copies.is_empty(),
            !["relay", "relays", "checks"].contains(&name),
            "{name}: {copies:?}"
        );
        for key in want.into_iter().chain(["limitation", "retention"]) {
            assert!(convention.iter().any(|c| c == key), "{key}: {convention:?}");
        }
    }
    // Each `null` of a golden document: the document without its key fails the schema.
    let mut with_null = BTreeSet::new();
    for name in V03_DOCUMENTS.into_iter().chain(v04_documents()) {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let mut nulls = Vec::new();
        null_paths(&doc, "", &mut nulls);
        for path in &nulls {
            let (parent, key) = path.rsplit_once('/').unwrap();
            let mut without = doc.clone();
            // a `null` of a list is an item with its place, and no key
            let Some(object) = without.pointer_mut(parent).unwrap().as_object_mut() else {
                continue;
            };
            object.remove(key);
            assert!(!schema_errors(name, &without).is_empty(), "{name}{path}");
        }
        if !nulls.is_empty() {
            with_null.insert(name);
        }
    }
    assert!(!with_null.contains("sessions"));
    assert!(with_null.len() > 18, "{with_null:?}");

    // A key that a request asks for has three states: absent when it does not, `null` when there is no value, and the
    // value. Each stays what it is, and a 0 or an empty text in place of `null` is refused or is another answer.
    for (name, key) in [
        ("events", "relays"),
        ("stats.events", "name"),
        ("stats.events", "nip"),
        ("stats.events", "disk_bytes"),
        ("stats.author_volume", "name"),
        ("stats.author_volume", "nip"),
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let with = |value: Option<Value>| {
            let mut doc = doc.clone();
            let item = doc["items"][0].as_object_mut().unwrap();
            item.remove(key);
            item.extend(value.map(|value| (key.to_owned(), value)));
            doc
        };
        for doc in [with(None), with(Some(Value::Null))] {
            assert_eq!(
                schema_errors(name, &doc),
                Vec::<String>::new(),
                "{name}.{key}"
            );
            let back = round_trip(name, &doc.to_string()).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&back).unwrap(),
                doc,
                "{name}.{key}"
            );
        }
        // a number that is not known is `null`, and 0 is another answer
        let zero = with(Some(if key == "disk_bytes" {
            json!("")
        } else {
            json!(0)
        }));
        assert!(!schema_errors(name, &zero).is_empty(), "{name}.{key}");
        assert!(round_trip(name, &zero.to_string()).is_err(), "{name}.{key}");
    }
    // A number of the index and of the summary that is not there: `null` with its key, and never the 0 of a count.
    for (name, paths) in [
        (
            "stats",
            &[
                "/items/1/now",
                "/items/1/links/now",
                "/items/5/now/series/0",
            ][..],
        ),
        (
            "stats.summary",
            &[
                "/items/0/compared",
                "/items/0/change",
                "/items/0/coverage_changed",
                "/items/0/coverage",
            ],
        ),
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        for path in paths {
            assert_eq!(doc.pointer(path), Some(&Value::Null), "{name}{path}");
        }
    }
}

/// The JSON pointer of each `null` of `value`.
fn null_paths(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Null => out.push(at.to_owned()),
        Value::Object(map) => {
            for (key, v) in map {
                null_paths(v, &format!("{at}/{key}"), out);
            }
        }
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                null_paths(v, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

/// One list of docs/spec/README.md#closed-lists.
struct ClosedList {
    name: String,
    /// The fields that hold a value of it, as the table names them: `level`, `live.socket`, `setup[].id`.
    fields: Vec<String>,
    values: Vec<String>,
    /// The table gives only examples of the values: the list itself is in another file.
    examples: bool,
}

/// The table of docs/spec/README.md#closed-lists.
fn closed_lists() -> Vec<ClosedList> {
    let quoted = |cell: &str| -> Vec<String> {
        cell.split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    };
    let lists: Vec<ClosedList> = section("README.md", "closed-lists")
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| List |"))
        .map(|l| {
            let cells: Vec<&str> = l.trim_matches('|').split(" | ").map(str::trim).collect();
            let [name, fields, values, _] = cells[..] else {
                panic!("{l}")
            };
            ClosedList {
                name: name.to_owned(),
                fields: quoted(fields),
                values: quoted(values),
                examples: values.contains('…') || values.contains("the list of"),
            }
        })
        .collect();
    assert!(lists.len() > 30, "{} lists", lists.len());
    lists
}

/// `word` is lower-case words joined by `join`.
fn is_token(word: &str, join: char) -> bool {
    word.split(join).all(|w| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

/// The value at the pointer `path` is of a field of the list: the parts of a field of the table are the last keys of
/// the path (`<x>` is any key); `last_status` and `last_check_reason` hold a `status` and a `reason`.
fn holds(list: &ClosedList, path: &str) -> bool {
    let mut keys: Vec<&str> = path
        .split('/')
        .skip(1)
        .filter(|k| k.parse::<usize>().is_err())
        .collect();
    let last = keys.pop().unwrap_or_default();
    let last = last
        .strip_prefix("last_check_")
        .or_else(|| last.strip_prefix("last_"))
        .unwrap_or(last);
    keys.push(last);
    list.fields.iter().any(|field| {
        let parts: Vec<&str> = field.split('.').map(|p| p.trim_end_matches("[]")).collect();
        keys.len() >= parts.len()
            && parts
                .iter()
                .rev()
                .zip(keys.iter().rev())
                .all(|(part, key)| part.starts_with('<') || part == key)
    })
}

/// The JSON pointer of each string of `value`.
fn string_paths(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::String(_) => out.push(at.to_owned()),
        Value::Object(map) => {
            for (key, v) in map {
                string_paths(v, &format!("{at}/{}", key.replace('/', "~1")), out);
            }
        }
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                string_paths(v, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

/// Property: every value of a closed list in the golden documents of the event, the relays, the counts, the author, the
/// coverage and the statistics is a value of that list, written as a snake_case token; a check reason and a state reason
/// keep their hyphens. A value that no list has is refused by the type and by the schema wherever the field has the type
/// of its list; the fields that hold the text of a row are named here.
/// Source of truth: the table of docs/spec/README.md#closed-lists, parsed here.
#[test]
fn closed_lists_are_tokens() {
    let lists = closed_lists();
    for list in &lists {
        let hyphens =
            ["state reason", "check reason", "problem type"].contains(&list.name.as_str());
        for value in &list.values {
            // The table cites the file that owns a list, and the start of a problem type.
            if value.contains(['#', '.']) || list.name == "exit code" {
                continue;
            }
            assert!(
                is_token(value, '_') || (hyphens && is_token(value, '-')),
                "{}: {value}",
                list.name
            );
        }
    }
    let mut visited = BTreeSet::new();
    let mut texts = BTreeSet::new();
    for name in V03_DOCUMENTS.into_iter().chain(v04_documents()) {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let mut paths = Vec::new();
        string_paths(&doc, "", &mut paths);
        for path in paths {
            let of: Vec<&ClosedList> = lists.iter().filter(|l| holds(l, &path)).collect();
            if of.is_empty() {
                continue;
            }
            let value = doc.pointer(&path).unwrap().as_str().unwrap();
            let known = of.iter().any(|l| l.values.iter().any(|v| v == value));
            let in_another_file = of.iter().any(|l| l.examples) && is_token(value, '-');
            assert!(known || in_another_file, "{name}{path}: {value}");
            visited.extend(of.iter().map(|l| l.name.as_str()));

            let mut unknown = doc.clone();
            *unknown.pointer_mut(&path).unwrap() = json!("no_such_value");
            let refused = !schema_errors(name, &unknown).is_empty();
            assert_eq!(
                refused,
                round_trip(name, &unknown.to_string()).is_err(),
                "{name}{path}"
            );
            if !refused {
                texts.insert(path.rsplit('/').next().unwrap().to_owned());
            }
        }
    }
    for list in [
        "storage level",
        "provenance",
        "relay state",
        "state reason",
        "health",
        "network",
        "relay class",
        "socket state",
        "method",
        "access",
        "session status",
        "check type",
        "check status",
        "check reason",
        "address family",
        "missing word",
        "outbox reason",
        "period",
        "replication count",
        "count basis",
    ] {
        assert!(visited.contains(list), "{list}: {visited:?}");
    }
    assert_eq!(
        texts.into_iter().collect::<Vec<_>>(),
        [
            "family",
            "last_check_reason",
            "reason",
            "socket",
            "state_reason"
        ]
    );
}

fn counts() -> PresenceCounts {
    PresenceCounts {
        relays: 10,
        served: 4,
        announced: 1,
        absent: 3,
        gone: 1,
        unknown: 2,
        gone_by_cause: GoneByCause {
            retention: 0,
            superseded: 0,
            deleted: Some(0),
            expired: 0,
            unexplained: 1,
        },
        unknown_by_reason: UnknownByReason {
            not_asked: 1,
            refused: 1,
            not_provable: 0,
            restricted_kind: 0,
            removed: 0,
        },
    }
}

#[test]
fn presence_counts_add_up() {
    let good = Presence::try_from(counts()).unwrap();
    assert_eq!(
        good.served + good.announced + good.absent + good.unknown,
        good.relays
    );

    let mut words = counts();
    words.served += 1;
    assert_eq!(
        Presence::try_from(words),
        Err(CountError::Sum {
            parts: "the four words",
            total: "relays",
            want: 10,
            sum: Some(11)
        })
    );
    let mut reasons = counts();
    reasons.unknown_by_reason.not_provable = 1;
    assert!(matches!(
        Presence::try_from(reasons),
        Err(CountError::Sum {
            parts: "unknown_by_reason",
            total: "unknown",
            want: 2,
            sum: Some(3)
        })
    ));
    let mut causes = counts();
    causes.gone = 2;
    assert!(matches!(
        Presence::try_from(causes.clone()),
        Err(CountError::Sum {
            parts: "gone_by_cause",
            total: "gone",
            ..
        })
    ));
    // with no number of `deleted`, the other causes may leave some relays to it, and never more than there are
    causes.gone_by_cause.deleted = None;
    assert!(Presence::try_from(causes.clone()).is_ok());
    causes.gone = 0;
    assert!(Presence::try_from(causes).is_err());
    // A sum past u64 never equals the total.
    let mut huge = counts();
    huge.served = u64::MAX;
    assert!(Presence::try_from(huge).is_err());

    let write = WriteRelayCounts {
        relay_list: "5c1e".into(),
        list_created_at: 1_790_812_911,
        declared: 4,
        served: 3,
        announced: 0,
        absent: 1,
        unknown: 1,
    };
    assert!(WriteRelays::try_from(write).is_err());

    // A document whose counts do not add up is refused when it is read, as when it is built.
    let event: Value = serde_json::from_str(&golden("event")).unwrap();
    for (path, value) in [
        ("/presence/served", 25),
        ("/presence/unknown_by_reason/refused", 15),
        ("/presence/gone_by_cause/unexplained", 2),
        ("/write_relays/absent", 2),
    ] {
        let mut bad = event.clone();
        *bad.pointer_mut(path).unwrap() = json!(value);
        let err = round_trip("event", &bad.to_string()).unwrap_err();
        assert!(err.to_string().contains("add up"), "{path}: {err}");
    }
    let mut bad: Value = serde_json::from_str(&golden("event_relays")).unwrap();
    bad["presence"]["absent"] = json!(1203);
    assert!(round_trip("event_relays", &bad.to_string()).is_err());
}

/// The values whose source comes in a later stage (the Design of issue #552), and the values that `status` did not read
/// (#1547, docs/spec/api.md#res-status): set to `null` in a golden document, each is read and written as `null`, never
/// `0` and never absent.
#[test]
fn value_without_source_is_null() {
    let cases: [(&str, &[&str]); 8] = [
        (
            "status",
            &[
                "/setup",
                "/config_hash",
                "/config_applied",
                "/generated_current",
                "/config_fix",
                "/roles/collect/config_applied",
                "/schema/postgres",
                "/seen",
                "/traffic/month_bytes",
                "/roles/collect/history/received_events",
                "/roles/collect/history/received_bytes",
                "/roles/collect/history/reached",
                "/roles/collect/history/held_by",
                "/roles/collect/history/days_left",
                "/roles/collect/history/end",
                "/roles/collect/history/present",
                "/roles/collect/governor/credit_share",
                "/roles/collect/governor/parts_max",
                "/roles/collect/governor/merge_pool_share",
                "/roles/collect/governor/delayed_inserts",
                "/lag/admit_s",
                "/lag/epoch_s",
                "/lag/chain_s",
                "/lag/derived_s",
                "/lag/live_p95_s",
                "/memory/collect/used_bytes",
                "/backup",
                "/notify",
                "/heartbeat",
                "/alerts",
                "/alerts_ended",
                "/warnings",
            ],
        ),
        (
            "event",
            &[
                "/marks/deletion_requested",
                "/marks/expired",
                "/marks/vanish_requested",
                "/references",
            ],
        ),
        (
            "relays",
            &[
                "/items/0/software",
                "/items/0/version",
                "/items/0/declared_nips",
                "/items/0/country",
                "/items/0/events_30d",
                "/items/0/seen_on_no_other",
                "/items/0/removals",
                "/items/0/reach",
            ],
        ),
        (
            "relay",
            &[
                "/collection",
                "/health_days",
                "/latest/nip11",
                "/latest/ssl",
                "/latest/dns",
                "/latest/http",
            ],
        ),
        ("author", &["/rank", "/counts", "/follows_change"]),
        (
            "stats.relay",
            &["/since", "/arrival_delay", "/removals", "/reach"],
        ),
        ("stats.authors", &["/one_time_keys", "/items/0/two_days"]),
        (
            "stats.cited",
            &[
                "/items/0/replies",
                "/items/0/quotes",
                "/items/0/reactions",
                "/items/0/reposts",
                "/items/0/zaps",
            ],
        ),
    ];
    for (name, paths) in cases {
        let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
        for path in paths {
            *doc.pointer_mut(path).unwrap() = Value::Null;
        }
        let back: Value =
            serde_json::from_str(&round_trip(name, &doc.to_string()).unwrap()).unwrap();
        for path in paths {
            let (parent, key) = path.rsplit_once('/').unwrap();
            let object = back.pointer(parent).unwrap().as_object().unwrap();
            assert_eq!(object.get(key), Some(&Value::Null), "{name}{path}");
        }
        assert_eq!(schema_errors(name, &back), Vec::<String>::new(), "{name}");
    }
    // `memory` always has its three services: one that is absent is refused, by the type and by the schema.
    let mut status: Value = serde_json::from_str(&golden("status")).unwrap();
    status["memory"]
        .as_object_mut()
        .unwrap()
        .remove("clickhouse");
    assert!(round_trip("status", &status.to_string()).is_err());
    assert!(!schema_errors("status", &status).is_empty());
    // The key of a value not read stays: the schema refuses a status document without it.
    for path in [
        "/alerts",
        "/config_hash",
        "/lag/chain_s",
        "/roles/collect/governor/parts_max",
        "/memory/collect/used_bytes",
        "/seen",
        "/traffic",
        "/alerts_ended",
    ] {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let mut without: Value = serde_json::from_str(&golden("status")).unwrap();
        let object = if parent.is_empty() {
            without.as_object_mut()
        } else {
            without.pointer_mut(parent).and_then(Value::as_object_mut)
        };
        object.unwrap().remove(key);
        assert!(!schema_errors("status", &without).is_empty(), "{path}");
    }
    // `reach` of `stats.relay` is the whole item of `stats.relay_reach` or `null`, never a share alone.
    let reach: Value = serde_json::from_str(&golden("stats.relay_reach")).unwrap();
    let (stats, back) = golden_with("stats.relay", |d| d["reach"] = reach["items"][0].clone());
    assert_eq!(back, Ok(stats.clone()));
    assert_eq!(schema_errors("stats.relay", &stats), Vec::<String>::new());
    let (stats, back) = golden_with("stats.relay", |d| {
        d["reach"] = json!({ "reachable_share": 0.971 });
    });
    assert!(back.is_err());
    assert!(!schema_errors("stats.relay", &stats).is_empty());

    // On the CLI a problem has no `request_id`, and a type's fields only in a problem of that type.
    let cli = ProblemDoc::new(
        ProblemType::Usage,
        "not a window".into(),
        "nothing was done".into(),
        Vec::new(),
    );
    let value = serde_json::to_value(&cli).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        BTreeSet::from_iter(keys),
        BTreeSet::from(["format", "type", "title", "status", "detail", "fix"])
    );
    assert_eq!(schema_errors("problem", &value), Vec::<String>::new());
}

// Property: the sentence of a request says of the relays what `presence.served` counts, the ones that gave the event with
// no removal known, and nothing where the presence is of an instant before the request. Source of truth:
// docs/spec/api.md#res-event, the definition of `served` in docs/spec/api.md#presence.
#[test]
fn a_request_says_what_presence_knows() {
    let said = |served: u64, at_ms: i64| {
        let mut doc: Value = serde_json::from_str(&golden("event")).unwrap();
        doc["marks"]["deletion_requested"] = json!(true);
        doc["deletion_request"] = json!({"id": "5e".repeat(32), "created_at": 1_796_799_600});
        // the words add up to the relays, and the reasons to the unknown ones
        let empty = |counts: &mut Value| {
            let of = counts.as_object_mut().unwrap().values_mut();
            of.for_each(|n| *n = json!(0));
        };
        let presence = &mut doc["presence"];
        empty(&mut presence["gone_by_cause"]);
        empty(&mut presence["unknown_by_reason"]);
        for key in ["announced", "absent", "gone", "unknown"] {
            presence[key] = json!(0);
        }
        presence["served"] = json!(served);
        presence["relays"] = json!(served);
        doc["presence"]["at_ms"] = json!(at_ms);
        let doc: EventDoc = serde_json::from_value(doc).unwrap();
        doc.asked().remove(0)
    };
    let request =
        "its author asked for its deletion 2026-12-09 07:00:00 UTC, request 5e5e5e5e…5e5e";
    let at = 1_796_799_600_000;
    for (served, known) in [
        (0, "no relay is known to have it"),
        (1, "1 relay served it, and no removal is known"),
        (2, "2 relays served it, and no removal is known"),
    ] {
        assert_eq!(said(served, at), format!("{request}; {known}"));
    }
    assert_eq!(said(2, at - 1), request);
}

// Property: an error shows a short wrong value as a JSON string before its reason, and never one that can be a secret or
// an address with a path or a user; a value that a person did not type whole is not shown. Source of truth:
// docs/spec/api.md#errors and docs/spec/security.md#secrets, the values written by hand.
#[test]
fn a_wrong_value_is_shown() {
    let said = |value: &str, reason: &str| ProblemField::of("since", value, reason).reason;
    assert_eq!(
        said("yesterday", "not a day 2026-11-28"),
        "\"yesterday\" is not a day 2026-11-28"
    );
    assert_eq!(said("7", "more than 5"), "\"7\": more than 5");
    assert_eq!(said("", "not a day"), "it is not a day");
    let shown = "x".repeat(40);
    assert_eq!(quoted(&shown), Some(format!("\"{shown}\"")));
    for hidden in [
        &"x".repeat(41),
        "nsec1vl029mgpspedva04g90v",
        "my NSEC1vl029",
        "67dea2ed018072d6",
        "topic=67DEA2ED018072D6x",
        "user:pw@relay.example",
        "relay.example/secret",
        "https://relay.example/inbox",
        "wss%3A%2F%2Frelay.example%2Finbox",
        "ws://localhost:7777/inbox",
    ] {
        assert_eq!(quoted(hidden), None, "{hidden}");
        assert_eq!(said(hidden, "not a day"), "it is not a day");
    }
    let control = quoted("a\u{1b}[31m\u{202e}\n").unwrap();
    assert!(!control.contains(['\u{1b}', '\u{202e}', '\n']), "{control}");
}

/// Property: the problem of `invalid-filter` lists each refused field in `errors`, each `field` cut at 256 characters,
/// and a problem of another type has no `errors` key. Source of truth: the example and the echo rule of
/// api.md#errors.
#[test]
fn problem_errors() {
    let text = example(
        "api.md",
        "errors",
        "$ curl -s 'http://localhost:7070/v1/events?kinds=70000",
    );
    let doc: ProblemDoc = serde_json::from_str(&text).unwrap();
    let fields: Vec<&str> = doc.errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["kinds", "limit"]);
    let back = serde_json::to_string(&doc).unwrap();
    assert_eq!(
        serde_json::from_str::<Ordered>(&back).unwrap(),
        serde_json::from_str::<Ordered>(&text).unwrap()
    );
    let value: Value = serde_json::from_str(&back).unwrap();
    assert_eq!(schema_errors("problem", &value), Vec::<String>::new());

    // A field name is input: characters are counted, not bytes, 256 of them stay whole, and what JSON escapes comes
    // back as it was.
    let hostile = "\"\n\u{1b}[31m\u{202e}";
    let (long, whole) = ("é".repeat(257), "x".repeat(256));
    let problem = ProblemDoc {
        errors: [long.as_str(), &whole, hostile, ""]
            .map(|f| bigbrotr_core::doc::ProblemField::new(f, "an unknown field".into()))
            .to_vec(),
        ..ProblemDoc::new(
            ProblemType::InvalidFilter,
            "The filter is not valid".into(),
            "4 unknown fields".into(),
            Vec::new(),
        )
    };
    let value: Value = serde_json::from_str(&serde_json::to_string(&problem).unwrap()).unwrap();
    let entry = |field: &str| json!({ "field": field, "reason": "an unknown field" });
    assert_eq!(
        value["errors"],
        json!([
            entry(&"é".repeat(256)),
            entry(&whole),
            entry(hostile),
            entry("")
        ])
    );
    assert_eq!(schema_errors("problem", &value), Vec::<String>::new());

    // `query-too-broad`: no key, not an empty list; `null` is no list.
    let mut broad: Value =
        serde_json::from_str(&round_trip("problem", &golden("problem")).unwrap()).unwrap();
    assert_eq!(broad["type"], "/docs/problems#query-too-broad");
    assert!(broad.get("errors").is_none());
    broad["errors"] = Value::Null;
    assert!(round_trip("problem", &broad.to_string()).is_err());
    assert!(!schema_errors("problem", &broad).is_empty());
}

// Property: an item of the relays of an event has one shape for each word: every key of the type is there, a schema of
// one object with no alternative takes it, and one key less is refused, but for `alias`, which only a sighting by an
// alias URL has. Source of truth: the items of the example of docs/spec/api.md#res-event-relays (`absent` twice and
// `unknown`), and a `served` one written here from the text of that section.
#[test]
fn event_relay_items_of_every_word() {
    let page: Value = serde_json::from_str(&golden("event_relays")).unwrap();
    let mut items = page["items"].as_array().unwrap().clone();
    items.push(json!({
        "relay": "wss://nos.lol", "presence": "served", "reason": null, "absent_as_of_ms": null,
        "first_seen_ms": 5,
        "sightings": [
            { "method": "import", "access": "anon", "import_id": 3, "first_seen_ms": 5, "delay_ms": null,
              "session": null, "alias": "wss://www.nos.lol" }
        ],
        "transitions": [], "proof": null
    }));
    let of_name = DOCUMENTS.iter().find(|d| d.name == "event_relays");
    let schema = (of_name.unwrap().schema)().to_value();
    let one = &schema["$defs"]["EventRelay"];
    assert_eq!(one["type"], "object");
    for word in ["anyOf", "oneOf"] {
        assert!(one.get(word).is_none(), "{one}");
    }
    let mut words = BTreeSet::new();
    for item in &items {
        let line = item.to_string();
        let read: EventRelay =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(serde_json::to_value(&read).unwrap(), *item);
        let errors = |value: &Value| {
            let mut errors = Vec::new();
            validate(&schema, one, value, "item", &mut errors);
            errors
        };
        assert_eq!(errors(item), Vec::<String>::new(), "{line}");
        for key in item.as_object().unwrap().keys() {
            let mut less = item.clone();
            less.as_object_mut().unwrap().remove(key);
            assert!(!errors(&less).is_empty(), "{line}: no {key}");
        }
        words.insert(read.presence.as_str());
    }
    assert_eq!(words, BTreeSet::from(["absent", "served", "unknown"]));
}

mod doc {
    use super::*;

    // Property: the event document reads and writes back unchanged with its two requests, `null` or not, and one
    // without the keys fails the committed schema and the type; `over_budget` is a value of `missing` in the committed
    // schema of each document that has the field. Source of truth: the golden event, and the committed schemas of every
    // crate, read as files.
    #[test]
    fn event_requests_in_schema() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let committed = |path: &std::path::Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        let schema = committed(std::path::Path::new(&format!(
            "{root}/core/schemas/event-1.json"
        )));
        let errors = |value: &Value| {
            let mut errors = Vec::new();
            validate(&schema, &schema, value, "event", &mut errors);
            errors
        };
        let mut event: Value = serde_json::from_str(&golden("event")).unwrap();
        let request = json!({ "id": "ab".repeat(32), "created_at": u64::MAX });
        for (deletion, vanish) in [(Value::Null, request.clone()), (request, Value::Null)] {
            event["deletion_request"] = deletion;
            event["vanish_request"] = vanish;
            let back: Value =
                serde_json::from_str(&round_trip("event", &event.to_string()).unwrap()).unwrap();
            assert_eq!(back, event);
        }
        for key in ["deletion_request", "vanish_request"] {
            let mut less = event.clone();
            less.as_object_mut().unwrap().remove(key);
            assert!(errors(&less).iter().any(|e| e.contains(key)), "{key}");
        }
        let mut with_missing = 0;
        for lane in std::fs::read_dir(root).unwrap() {
            let Ok(files) = std::fs::read_dir(lane.unwrap().path().join("schemas")) else {
                continue;
            };
            for file in files {
                let path = file.unwrap().path();
                let schema = committed(&path);
                if schema["properties"].get("missing").is_none() {
                    continue;
                }
                with_missing += 1;
                let words = &schema["$defs"]["MissingWord"].to_string();
                assert!(
                    words.contains("\"over_budget\""),
                    "{}: {words}",
                    path.display()
                );
            }
        }
        assert!(with_missing > 0);
    }
}

fn spec(name: &str) -> String {
    let path = format!("{}/../../docs/spec/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The JSON document that follows `command` in the code block of `anchor`, up to the next command or the end of the
/// block.
fn example(file: &str, anchor: &str, command: &str) -> String {
    let text = spec(file);
    let section = &text[text.find(&format!("<a id=\"{anchor}\"></a>")).unwrap()..];
    let start = section.find(command).unwrap() + command.len();
    let body = &section[start..];
    let end = [body.find("\n$ "), body.find("\n```")]
        .into_iter()
        .flatten()
        .min()
        .unwrap();
    body[body.find('\n').unwrap()..end].to_owned()
}

/// `bigbrotr status --json` of cli.md#status is the same document as the api.md example: it reads and writes back
/// unchanged, a role that does not run and an engine with no reading absent.
#[test]
fn status_of_cli_md() {
    let text = example("cli.md", "status", "$ bigbrotr status --json");
    let back = round_trip("status", &text).unwrap();
    assert_eq!(
        serde_json::from_str::<Ordered>(&back).unwrap(),
        serde_json::from_str::<Ordered>(&text).unwrap()
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(schema_errors("status", &value), Vec::<String>::new());
    assert!(value["roles"].get("serve").is_none());
    assert_eq!(value["alerts"], json!([]));
}

/// The status document takes the words of the vocabulary: a share of a counted whole is `*_share`, a guard is a guard,
/// and the paused collect of api.md#res-status is a state of its own. Source of truth: docs/spec/api.md#res-status (the
/// sentence on the words) and docs/spec/README.md#vocabulary.
#[test]
fn status_takes_the_words_of_the_vocabulary() {
    let status: Value = serde_json::from_str(&golden("status")).unwrap();
    for path in [
        "/roles/collect/ingest/dedupe_hit_share",
        "/roles/collect/ingest/repeated_bodies_share",
        "/roles/collect/ingest/received_per_s",
        "/roles/collect/governor/credit_share",
        "/roles/collect/governor/merge_pool_share",
        "/disk/collection_guard_bytes",
        "/disk/history_guard_bytes",
        "/disk/days_to_history_guard",
        "/roles/serve/access_mode",
    ] {
        assert!(status.pointer(path).is_some(), "{path}");
    }
    let path = format!("{}/schemas/status-1.json", env!("CARGO_MANIFEST_DIR"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for key in keys(&schema).keys() {
        let name = key.rsplit('.').next().unwrap();
        assert!(
            !name.ends_with("_ratio") && !name.contains("_stop_"),
            "{key}"
        );
    }
    assert_eq!(status["roles"]["collect"]["state"], "paused");
    let heartbeat = &status["setup"][0];
    assert_eq!(heartbeat["id"], "heartbeat");
    assert!(
        heartbeat["fix"]
            .as_array()
            .unwrap()
            .contains(&json!("bigbrotr config env"))
    );
}

/// Every key of `bigbrotr.status/1` at v0.2, objects and their keys; `[]` stands for the items of an array. The
/// committed schema keeps each with its type (docs/spec/code.md#migrations); a value that `status` may not read takes
/// `null` too (the `DECISIONS.md` row of "not read", docs/spec/api.md#res-status).
const V02: &[(&str, &str)] = &[
    ("format", "string"),
    ("bigbrotr", "string"),
    ("as_of_ms", "integer"),
    ("config_hash", "null|string"),
    ("schema", "object"),
    ("schema.postgres", "integer|null"),
    ("roles", "object"),
    ("roles.collect", "object"),
    ("roles.collect.state", "string"),
    ("roles.collect.since_ms", "integer"),
    ("roles.collect.heartbeat_age_s", "integer"),
    ("roles.collect.relays", "object"),
    ("roles.collect.relays.live", "integer"),
    ("roles.collect.relays.beyond_live_budget", "integer"),
    ("roles.collect.relays.beyond_traffic", "integer"),
    ("roles.collect.relays.no_live", "object"),
    ("roles.collect.relays.no_live.auth_required", "integer"),
    ("roles.collect.relays.no_live.blocked", "integer"),
    (
        "roles.collect.relays.no_live.broad_filters_refused",
        "integer",
    ),
    ("roles.collect.relays.connecting", "integer"),
    ("roles.collect.relays.first_dial", "integer"),
    ("roles.collect.relays.backoff", "integer"),
    ("roles.collect.relays.paused", "integer"),
    ("roles.collect.relays.refusing", "integer"),
    ("roles.collect.relays.history", "integer"),
    ("roles.collect.relays.history_done", "integer"),
    ("roles.collect.ingest", "object"),
    ("roles.collect.ingest.events_per_s", "number"),
    ("roles.collect.ingest.received_per_s", "number"),
    ("roles.collect.ingest.dedupe_hit_share", "number"),
    ("roles.collect.ingest.repeated_bodies_share", "number"),
    ("roles.collect.governor", "object"),
    ("roles.collect.governor.credit_share", "null|number"),
    ("roles.collect.governor.parts_max", "integer|null"),
    ("roles.collect.governor.merge_pool_share", "null|number"),
    ("roles.collect.governor.wanted", "integer"),
    ("roles.collect.governor.delayed_inserts", "integer|null"),
    ("lag", "object"),
    ("lag.admit_s", "null|number"),
    ("lag.epoch_s", "null|number"),
    ("lag.chain_s", "null|number"),
    ("lag.derived_s", "null|number"),
    ("lag.live_p95_s", "null|number"),
    ("disk", "null|object"),
    ("disk.used_bytes", "integer"),
    ("disk.free_bytes", "integer"),
    ("disk.refuse_bytes", "integer"),
    ("disk.collection_guard_bytes", "integer"),
    ("disk.history_guard_bytes", "integer"),
    ("disk.days_to_history_guard", "integer|null"),
    ("memory", "object"),
    ("memory.collect", "object"),
    ("memory.collect.used_bytes", "integer|null"),
    ("memory.collect.limit_bytes", "integer"),
    ("alerts", "array|null"),
    ("alerts[]", "object"),
    ("alerts[].name", "string"),
    ("alerts[].since_ms", "integer"),
    ("alerts[].value", "string"),
    ("alerts[].fix", "array"),
    ("alerts[].fix[]", "string"),
    ("alerts[].doc", "string"),
    ("warnings", "array|null"),
    ("warnings[]", "object"),
    ("warnings[].name", "string"),
    ("warnings[].since_ms", "integer"),
    ("warnings[].value", "string"),
    ("warnings[].fix", "array"),
    ("warnings[].fix[]", "string"),
    ("warnings[].doc", "string"),
];

#[test]
fn status_keeps_the_keys_of_v02() {
    let path = format!("{}/schemas/status-1.json", env!("CARGO_MANIFEST_DIR"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let keys = keys(&schema);
    for (key, ty) in V02 {
        assert_eq!(keys.get(*key).map(String::as_str), Some(*ty), "{key}");
    }
    // The keys of v0.3 joined them.
    for key in [
        "verdict.state",
        "setup[].id",
        "config_applied",
        "generated_current",
        "collects",
        "config_fix",
        "roles.collect.config_applied",
        "roles.collect.bottleneck",
        "roles.census.relays.addresses_cdn",
        "roles.serve.access_mode",
        "roles.collect.history.days_left",
        "seen.events_today",
        "disk.volume_bytes",
        "alerts[].severity",
        "alerts_ended[].ended_ms",
        "roles.maintain.next[].job",
        "roles.maintain.text_index",
        "roles.maintain.rank",
        "memory.clickhouse.limit_bytes",
        "backup.verify.cycle_done",
        "backup.verify.last_proven_ms",
        "notify.on",
        "heartbeat.last_error",
    ] {
        assert!(keys.contains_key(key), "{key}");
    }
    // The key of v0.4: the removal that `keep` announced, or null.
    for (key, ty) in [
        ("roles.maintain.keep", "null|object"),
        ("roles.maintain.keep.month", "string"),
        ("roles.maintain.keep.at_ms", "integer"),
        ("roles.maintain.keep.keep", "string"),
    ] {
        assert_eq!(keys.get(key).map(String::as_str), Some(ty), "{key}");
    }
}

/// The first line of the section `anchor` of a spec file that starts with `prefix`.
fn spec_line(file: &str, anchor: &str, prefix: &str) -> String {
    let text = spec(file);
    let section = &text[text
        .find(&format!("<a id=\"{anchor}\"></a>"))
        .unwrap_or_else(|| panic!("{file}#{anchor}"))..];
    section
        .lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("{file}#{anchor}: no line {prefix:?}"))
        .to_owned()
}

/// A reference screen of the terminal (docs/spec/cli.md#reference-screens).
fn screen_text(screen: &str) -> String {
    let path = format!(
        "{}/../bigbrotr/screens/{screen}.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The first line of a reference screen that starts with `prefix`.
fn screen_line(screen: &str, prefix: &str) -> String {
    screen_text(screen)
        .lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("{screen}: no line {prefix:?}"))
        .to_owned()
}

/// The numbers of a line of text, in order.
fn numbers(line: &str) -> Vec<u64> {
    line.split(|c: char| !c.is_ascii_digit())
        .filter(|w| !w.is_empty())
        .map(|w| w.parse().unwrap())
        .collect()
}

/// The text between `after` and the next `until` in `line`.
fn between<'a>(line: &'a str, after: &str, until: &str) -> &'a str {
    let rest = &line[line
        .find(after)
        .unwrap_or_else(|| panic!("{after:?} in {line}"))
        + after.len()..];
    &rest[..rest.find(until).unwrap_or(rest.len())]
}

/// The golden relay after `edit`, checked by its schema, read into `RelayDoc` and written back unchanged; `Err` names
/// the schema errors or why the type refused it.
fn relay_with(edit: impl FnOnce(&mut Value)) -> Result<RelayDoc, String> {
    let mut doc: Value = serde_json::from_str(&golden("relay")).unwrap();
    edit(&mut doc);
    let errors = schema_errors("relay", &doc);
    if !errors.is_empty() {
        return Err(format!("schema: {errors:?}"));
    }
    let typed: RelayDoc = serde_json::from_value(doc.clone()).map_err(|e| e.to_string())?;
    let back = serde_json::to_value(&typed).unwrap();
    assert_eq!(back, doc, "written back as read");
    Ok(typed)
}

// Property: every fact that the `limited` and `pace` lines of docs/spec/census.md#reading print, and the target that
// the screen of an alias (docs/spec/cli.md#relay) prints, is a field of `bigbrotr.relay/1` that reads and writes back
// unchanged and is valid under its schema: so the render prints those lines from the document alone (#1722).
// Source of truth: the lines of the specification and of that screen, parsed here; the document is built from what the
// parse found.
#[test]
fn relay_lines_are_fields() {
    // limited   12 rounds in 24 h: new connections fail while … (HTTP 503 without Retry-After)
    let line = spec_line("census.md", "reading", "limited ");
    let n = numbers(&line);
    let (count, hours, status) = (n[0], n[1], u16::try_from(n[2]).unwrap());
    assert!(
        line.contains(&format!("(HTTP {status} without Retry-After)")),
        "{line}"
    );
    let doc = relay_with(|d| {
        d["limited"] = json!({ "last": format!("{hours}h"), "count": count,
            "answer": { "reason": "http", "http_status": status, "retry_after": null } });
    })
    .unwrap();
    let answer = doc.limited.answer.as_ref().unwrap();
    assert_eq!((doc.limited.last.as_str(), doc.limited.count), ("24h", 12));
    assert_eq!(
        (
            answer.reason,
            answer.http_status,
            answer.retry_after.as_deref()
        ),
        (CheckReason::Http, Some(503), None)
    );

    // pace      checked every 7.5 h, not every 30 min: host relay.example.com has 40 active relays (the census opens …)
    let line = spec_line("census.md", "reading", "pace ");
    let n = numbers(&line);
    let host = between(&line, ": host ", " has ");
    let doc = relay_with(|d| {
        d["pace"] = json!({ "interval_s": n[0] * 3600 + n[1] * 360, "base_interval_s": n[2] * 60,
            "stretched": true, "host": host, "host_active_relays": n[3], "host_ceiling_per_h": n[4] });
    })
    .unwrap();
    let pace = doc.pace.unwrap();
    assert_eq!(
        (pace.interval_s, pace.base_interval_s, pace.stretched),
        (27_000, 1800, true)
    );
    assert_eq!(
        (
            pace.host.as_str(),
            pace.host_active_relays,
            pace.host_ceiling_per_h
        ),
        ("relay.example.com", 40, 10)
    );

    // An alias: its address, `state` alias, its target, and no pace: the census does not measure it.
    let head = screen_line(
        "relay/show-alias",
        "relay       wss://relay.example.com/inbox",
    );
    let state = screen_line("relay/show-alias", "state       ○ alias ");
    let target = between(&state, " of ", "\n");
    let doc = relay_with(|d| {
        d["relay"] = json!(head.split_whitespace().last().unwrap());
        d["state"] = json!("alias");
        d["alias_of"] = json!(target);
        d["pace"] = Value::Null;
        d["live"] = Value::Null;
    })
    .unwrap();
    assert_eq!(doc.alias_of.as_deref(), Some("wss://relay.example.com"));
    assert!(doc.pace.is_none());
}

// Property: the facts of one line agree, as one read of the store gives them; a document whose parts come from two
// reads (a count of one instant and the answer of another, an interval stretched after `stretched` was read) is
// refused when it is read, as when it is built. Source of truth: docs/spec/census.md#pace (the host ceiling only
// lengthens the interval, `stretched` says it did) and docs/spec/api.md#res-relay (`answer` null with `count` 0).
#[test]
fn line_facts_from_two_reads_are_refused() {
    let answer = json!({ "reason": "timeout", "http_status": null, "retry_after": null });
    for (count, answer, good) in [
        (0, Value::Null, true),
        (3, answer.clone(), true),
        (0, answer.clone(), false),
        (3, Value::Null, false),
    ] {
        let read = relay_with(|d| {
            d["limited"] = json!({ "last": "24h", "count": count, "answer": answer });
        });
        assert_eq!(
            read.is_ok(),
            good,
            "count {count}, answer {answer}: {:?}",
            read.err()
        );
        let built = Limited::try_from(LimitedRounds {
            last: "24h".into(),
            count,
            answer: serde_json::from_value(answer.clone()).unwrap(),
        });
        assert_eq!(built.is_ok(), good, "built: count {count}");
    }
    // The base is the interval that census.md#cadence gives the relay; a relay checked once a day by that table is
    // not stretched.
    for (interval, base, stretched, good) in [
        (1800, 1800, false, true),
        (3600, 1800, true, true),
        // dormant, or active and up while it refuses with HTTP 403 for 7 days: once a day
        (86_400, 86_400, false, true),
        (1800, 1800, true, false),
        (3600, 1800, false, false),
        (900, 1800, false, false),
        (900, 1800, true, false),
    ] {
        let fields = PaceFields {
            interval_s: interval,
            base_interval_s: base,
            stretched,
            host: "relay.example.com".into(),
            host_active_relays: 40,
            host_ceiling_per_h: 60,
        };
        let read = relay_with(|d| d["pace"] = serde_json::to_value(&fields).unwrap());
        assert_eq!(read.is_ok(), good, "{fields:?}: {:?}", read.err());
        let built = Pace::try_from(fields.clone());
        assert_eq!(built.is_ok(), good, "built: {fields:?}");
        if let Err(e) = built {
            assert!(e.to_string().starts_with("pace: "), "{e}");
        }
    }
}

// Property: the `pace` of a `down` relay that collect reads, the larger of 900 and the nominal wait after its last
// failed connection (the run counted over both roles), reads as a document, and the stale rule (3 × `pace.interval_s`
// from the `at` of the last stored check, docs/spec/api.md#conventions) is not passed before the row of the next
// connection is stored: at every step of a run, the 2 s steps and the changes at 1 h and 24 h too, and when collect
// begins to read a relay that the census's ladder holds.
// Source of truth: the ladder of docs/spec/collect.md#backoff, walked from the first failure with
// `core::retry::failure` (tests/retry.rs checks it against the table); the times of the connections at its two
// changes, worked out by hand: 2 + 4 + … + 512 = 1,022; + 3 × 900 = 3,722; + 22 × 3600 = 82,922; + 3600 = 86,522; the
// open timeouts and the registry read of collect, parsed from docs/spec/collect.md.
#[test]
fn a_down_relay_that_collect_reads_has_a_pace() {
    // Connection limits: open timeout 10 s on clearnet, 30 s on Tor. …
    let limits = numbers(&spec_line(
        "collect.md",
        "dial-guard",
        "Connection limits: ",
    ));
    let open_timeouts_ms = [limits[0] * 1000, limits[1] * 1000];
    // collect reads the registry every 30 s (start value). …
    let registry_read_ms = numbers(&spec_line(
        "collect.md",
        "relays",
        "collect reads the registry every ",
    ))[0]
        * 1000;
    assert_eq!(
        (open_timeouts_ms, registry_read_ms),
        ([10_000, 30_000], 30_000)
    );

    let wait_ms = |failures: usize, since_first_s: u64, spread: i32| {
        let failures = u32::try_from(failures).unwrap();
        let wait = retry::failure(failures, Duration::from_secs(since_first_s), spread);
        u64::try_from(wait.as_millis()).unwrap()
    };
    let pace_s = |failures: usize, since_first_s: u64| {
        (wait_ms(failures, since_first_s, 0) / 1000).max(retry::FIRST_HOUR_MAX_S)
    };
    // The document of the relay with this pace; the time after which the stale rule calls its last check old.
    let stale_after_ms = |pace_s: u64| {
        let doc = relay_with(|d| {
            d["health"] = json!("down");
            d["pace"]["interval_s"] = json!(pace_s);
            d["pace"]["base_interval_s"] = json!(pace_s);
        })
        .unwrap_or_else(|e| panic!("pace {pace_s}: {e}"));
        assert!(doc.collected, "collect reads it");
        let pace = doc.pace.unwrap();
        assert!(!pace.stretched, "the ladder has no stretch");
        3 * 1000 * u64::from(pace.interval_s)
    };
    // From the `at` of a failed connection to the stored row of the next one: its own open timeout, the wait with the
    // most spread, the open timeout of the next.
    let next_row_ms = |timeout_ms: u64, failures: usize, since_first_s: u64| {
        timeout_ms + wait_ms(failures, since_first_s, SPREAD_PERMILLE) + timeout_ms
    };

    // One run of failures: (seconds from its first failed connection to this one, the nominal wait after it).
    let mut run: Vec<(u64, u64)> = vec![];
    let mut since_first_s = 0;
    while since_first_s <= 86_522 {
        let nominal_s = wait_ms(run.len() + 1, since_first_s, 0) / 1000;
        run.push((since_first_s, nominal_s));
        since_first_s += nominal_s;
    }
    assert_eq!(run[0], (0, 2));
    assert_eq!(run[12], (3_722, 3_600), "the connection that passes 1 h");
    assert_eq!(run[34], (82_922, 3_600));
    assert_eq!(run[35], (86_522, 21_600), "the connection that passes 24 h");
    assert_eq!(
        [0, 12, 35].map(|i| pace_s(i + 1, run[i].0)),
        [900, 3_600, 21_600]
    );
    for (i, &(since_first_s, _)) in run.iter().enumerate() {
        let stale = stale_after_ms(pace_s(i + 1, since_first_s));
        for timeout_ms in open_timeouts_ms {
            let next = next_row_ms(timeout_ms, i + 1, since_first_s);
            assert!(stale > next, "at {since_first_s} s: {stale} ms, {next} ms");
        }
    }
    // The wait that ended at a connection is not the value: where the ladder changes, 3 × it ends before the earliest
    // next connection. The bare wait of a short step is not the value: 3 × 2 s ends before the next row is stored.
    for change in [12, 35] {
        let earliest_next = wait_ms(change + 1, run[change].0, -SPREAD_PERMILLE);
        assert!(3 * 1000 * run[change - 1].1 < earliest_next, "at {change}");
    }
    assert!(3 * 1000 * run[0].1 < next_row_ms(open_timeouts_ms[0], 1, 0));

    // collect begins to read a relay that the census took to `down`: after 3 failed checks in 48 min, or with the
    // census's ladder at 6 h. The run goes on over the rows of both roles; collect's own ladder starts at 2 s.
    for (census_failures, census_since_s) in [(3, 2_880), (36, 86_522)] {
        let stale = stale_after_ms(pace_s(census_failures, census_since_s));
        // Before collect's first row: the census's wait was not over, collect reads the registry, then dials.
        let census_wait_ms = wait_ms(census_failures, census_since_s, SPREAD_PERMILLE);
        for timeout_ms in open_timeouts_ms {
            let first_row = census_wait_ms + registry_read_ms + timeout_ms;
            assert!(
                stale > first_row,
                "{census_failures} census checks: {first_row} ms"
            );
        }
        let mut own_since_s = 0;
        for own_failures in 1..=40 {
            let stale = stale_after_ms(pace_s(
                census_failures + own_failures,
                census_since_s + own_since_s,
            ));
            for timeout_ms in open_timeouts_ms {
                let next = next_row_ms(timeout_ms, own_failures, own_since_s);
                assert!(
                    stale > next,
                    "collect failure {own_failures}: {stale} ms, {next} ms"
                );
            }
            own_since_s += wait_ms(own_failures, own_since_s, 0) / 1000;
        }
    }
}

// Property: an answer that no `limited` round can have is refused, and a stranger's text in a kept header, a host or
// an alias target is kept byte for byte: the document never rewrites a fact (the render makes it inert,
// docs/spec/security.md#output). Source of truth: docs/spec/census.md#check-result (`http_status` with the reason
// `http`, the kept headers of an HTTP answer, the closed reason list) and #health-evidence (`blocked-address` is
// never `limited`).
#[test]
fn hostile_limited_answers() {
    let hostile = "\u{1b}[2J\u{1b}]0;owned\u{7}\u{202e}gpj.exe\n\tx";
    for (answer, good) in [
        (
            json!({ "reason": "http", "http_status": 429, "retry_after": hostile }),
            true,
        ),
        (
            json!({ "reason": "rate-limited", "http_status": null, "retry_after": null }),
            true,
        ),
        (
            json!({ "reason": hostile, "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "HTTP", "http_status": 503, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "blocked-address", "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "timeout", "http_status": 503, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "http", "http_status": null, "retry_after": null }),
            false,
        ),
        (
            json!({ "reason": "timeout", "http_status": null, "retry_after": "600" }),
            false,
        ),
    ] {
        let read = relay_with(|d| {
            d["limited"] = json!({ "last": "24h", "count": 1, "answer": answer });
        });
        assert_eq!(read.is_ok(), good, "{answer}: {:?}", read.err());
    }
    let doc = relay_with(|d| {
        d["limited"] = json!({ "last": "24h", "count": 1,
            "answer": { "reason": "http", "http_status": 429, "retry_after": hostile } });
        d["pace"]["host"] = json!(hostile);
    })
    .unwrap();
    let answer = doc.limited.answer.as_ref().unwrap();
    assert_eq!(answer.retry_after.as_deref(), Some(hostile));
    assert_eq!(doc.pace.as_ref().unwrap().host, hostile);
    // An alias has no pace (api.md#res-relay).
    let alias = relay_with(|d| {
        d["state"] = json!("alias");
        d["alias_of"] = json!(hostile);
        d["pace"] = Value::Null;
    })
    .unwrap();
    assert_eq!(alias.alias_of.as_deref(), Some(hostile));
}

// Property: `bigbrotr.event/1` holds the count of stored versions of a coordinate that the address line of
// the screen event/coordinate prints ("current version of 3"); the count includes the event itself, so 0 is refused by
// the type and by the schema; an event stored at `meta` keeps its count, an addressable one too
// (docs/spec/data.md#current-state, "Levels"), while its fields `tags`, `content` and `sig` are `null`. Source of
// truth: the line of that screen (docs/spec/cli.md#event), parsed here, and data.md#current-state.
#[test]
fn event_holds_its_versions() {
    let line = screen_line("event/coordinate", "         current version of ");
    let versions = numbers(&line)[0];
    let event: Value = serde_json::from_str(&golden("event")).unwrap();
    assert_eq!(event["versions"], Value::Null, "kind 1 has no coordinate");
    let with = |kind: u16, level: &str, versions: Value| {
        let mut doc = event.clone();
        doc["event"]["kind"] = json!(kind);
        doc["level"] = json!(level);
        if level == "meta" {
            for key in ["content", "tags", "sig"] {
                doc["event"][key] = Value::Null;
            }
        }
        doc["versions"] = versions;
        doc
    };
    let addressable = with(30023, "full", json!(versions));
    let back = round_trip("event", &addressable.to_string()).unwrap();
    let typed: EventDoc = serde_json::from_str(&back).unwrap();
    assert_eq!(typed.versions.map(u64::from), Some(3));
    assert_eq!(schema_errors("event", &addressable), Vec::<String>::new());

    let zero = with(30023, "full", json!(0));
    assert!(round_trip("event", &zero.to_string()).is_err());
    assert!(!schema_errors("event", &zero).is_empty());

    for doc in [with(30023, "meta", json!(3)), with(10002, "meta", json!(4))] {
        let back: Value =
            serde_json::from_str(&round_trip("event", &doc.to_string()).unwrap()).unwrap();
        assert_eq!(back, doc);
        assert_eq!(schema_errors("event", &doc), Vec::<String>::new());
    }
}

/// The keys of `bigbrotr.checks/1` before the fields of the check types, with their types: the new fields only add
/// keys to them (docs/spec/code.md#migrations).
const CHECKS_BEFORE: &[(&str, &str)] = &[
    ("as_of_ms", "integer"),
    ("format", "string"),
    ("items", "array"),
    ("items[]", "object"),
    ("items[].at_ms", "integer"),
    ("items[].ms", "integer|null"),
    ("items[].reason", "string"),
    ("items[].reason_text", "string"),
    ("items[].round", "integer"),
    ("items[].status", "string"),
    ("items[].type", "string"),
    ("next", "null|string"),
    ("cost", "object"),
    ("cost.ms", "integer"),
    ("cost.rows", "integer|null"),
    ("plan", "string"),
    ("relay", "string"),
];

/// The keys of the check types of v0.5 in an item of another type, in their order: each `null`.
const V05_NULLS: &str = r#""probe_event": null, "probe_age_s": null, "software": null,
    "version": null, "declared_nips": null, "limitation": null, "retention": null, "conformance_errors": null,
    "rule_version": null, "http_status": null, "server": null, "a": null, "aaaa": null, "verify": null,
    "not_after_ms": null, "issuer": null, "asn": null, "as_org": null, "prefix": null, "edge": null, "country": null"#;

/// The keys that the fields of the check types add to `CHECKS_BEFORE`, with their types: each holds `null` on a row of
/// another type. `phases_ms`, `limitation` and `retention` add the keys of their objects below them.
const CHECKS_ADDED: &[(&str, &str)] = &[
    ("items[].family", "null|string"),
    ("items[].ip", "null|string"),
    ("items[].cdn", "null|string"),
    ("items[].phases_ms", "null|object"),
    ("items[].events", "integer|null"),
    ("items[].probe_event", "null|string"),
    ("items[].probe_age_s", "integer|null"),
    ("items[].software", "null|string"),
    ("items[].version", "null|string"),
    ("items[].declared_nips", "array|null"),
    ("items[].limitation", "null|object"),
    ("items[].retention", "array|null"),
    ("items[].conformance_errors", "array|null"),
    ("items[].rule_version", "integer|null"),
    ("items[].http_status", "integer|null"),
    ("items[].server", "null|string"),
    ("items[].a", "array|null"),
    ("items[].aaaa", "array|null"),
    ("items[].verify", "null|string"),
    ("items[].not_after_ms", "integer|null"),
    ("items[].issuer", "null|string"),
    ("items[].asn", "integer|null"),
    ("items[].as_org", "null|string"),
    ("items[].prefix", "null|string"),
    ("items[].edge", "boolean|null"),
    ("items[].country", "null|string"),
];

/// An item of `kind` with every field of a check type `null`, as a page written before them reads.
fn blank_item(kind: &str) -> CheckItem {
    serde_json::from_value(
        json!({ "type": kind, "round": 1750, "status": "ok", "ms": null,
        "at_ms": 1_796_816_403_000_i64 }),
    )
    .unwrap()
}

/// A checks page of one item, as JSON.
fn checks_page(item: Value) -> Value {
    let mut page: Value = serde_json::from_str(&golden("checks")).unwrap();
    page["items"] = json!([item]);
    page
}

// Property: an item of the checks page carries the fields of its check type with the names of `latest.open` and
// `latest.read`, each `null` on a row of another type and never absent; a phase not reached is `null`, never 0; a
// `read` row keeps the `events` count of its row (`UInt32`), so a relay that sends more than the `limit` of 1 keeps
// its count; a value out of range or of another type is refused by the type and by the schema; a page written before
// these keys is refused by the schema and reads them as `null`; the example of api.md is the golden document and is valid; the
// schema only adds keys.
// Source of truth: docs/spec/api.md#res-relay (the checks example and `latest` of the relay example), the column types
// of `checks` in docs/spec/data.md, and the JSON written here by hand.
#[test]
fn check_item_fields() {
    let text = example(
        "api.md",
        "res-relay",
        "$ curl -s 'http://localhost:7070/v1/relays/wss/relay.primal.net/-/checks?type=open&since=1796688000&limit=2'",
    );
    assert_eq!(
        serde_json::from_str::<Ordered>(&text).unwrap(),
        serde_json::from_str::<Ordered>(&golden("checks")).unwrap(),
        "the example of api.md is the golden document"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(schema_errors("checks", &value), Vec::<String>::new());

    // An `ok` open of a `ws://` relay: no TLS phase, an address behind a CDN.
    let open = CheckItem {
        kind: CheckType::Open,
        status: CheckStatus::Ok,
        ms: Some(42),
        family: Some("v4".into()),
        ip: Some("198.51.100.7".into()),
        cdn: Some("cloudflare".into()),
        phases_ms: Some(Phases {
            dns: Some(5),
            tcp: Some(20),
            tls: None,
            upgrade: Some(22),
        }),
        ..blank_item("open")
    };
    let open_text = format!(
        r#"{{"type": "open", "round": 1750, "status": "ok", "ms": 42, "family": "v4",
        "ip": "198.51.100.7", "cdn": "cloudflare", "phases_ms": {{"dns": 5, "tcp": 20, "tls": null, "upgrade": 22}},
        "events": null, {V05_NULLS}, "at_ms": 1796816403000}}"#
    );
    // A `read` that got its `EOSE` after one event.
    let read = CheckItem {
        ms: Some(64),
        events: Some(1),
        ..blank_item("read")
    };
    let read_text = format!(
        r#"{{"type": "read", "round": 1750, "status": "ok", "ms": 64, "family": null, "ip": null,
        "cdn": null, "phases_ms": null, "events": 1, {V05_NULLS}, "at_ms": 1796816403000}}"#
    );
    let (open_json, read_json): (Value, Value) = (
        serde_json::from_str(&open_text).unwrap(),
        serde_json::from_str(&read_text).unwrap(),
    );
    for (item, want, want_text) in [
        (&open, &open_json, open_text.as_str()),
        (&read, &read_json, read_text.as_str()),
    ] {
        let text = serde_json::to_string(item).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&text).unwrap(),
            serde_json::from_str::<Ordered>(want_text).unwrap(),
            "keys, values and order"
        );
        assert_eq!(&serde_json::from_str::<CheckItem>(&text).unwrap(), item);
        assert_eq!(
            schema_errors("checks", &checks_page(want.clone())),
            Vec::<String>::new()
        );
    }
    // The same fields and words as `latest.open` and `latest.read` of the relay example.
    let relay: Value = serde_json::from_str(&golden("relay")).unwrap();
    for key in ["family", "ip", "cdn", "phases_ms"] {
        assert!(relay["latest"]["open"].get(key).is_some(), "{key}");
    }
    let phases: BTreeSet<&String> = relay["latest"]["open"]["phases_ms"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(
        phases,
        open_json["phases_ms"].as_object().unwrap().keys().collect()
    );
    assert!(relay["latest"]["read"].get("events").is_some());

    // A relay that floods the `limit` of 1: the row keeps its count, up to the largest `UInt32`.
    let mut flood = read_json.clone();
    flood["events"] = json!(u32::MAX);
    let back: Value = serde_json::from_str(
        &round_trip("checks", &checks_page(flood.clone()).to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(back["items"][0], flood);
    assert_eq!(
        schema_errors("checks", &checks_page(flood)),
        Vec::<String>::new()
    );

    // Out of range or of another type: refused by the type and by the schema.
    for (key, bad) in [
        ("/events", json!(u64::from(u32::MAX) + 1)),
        ("/events", json!(-1)),
        ("/phases_ms/tcp", json!(-1)),
        ("/phases_ms/dns", json!("18")),
        ("/phases_ms", json!(0)),
        ("/family", json!(4)),
        ("/ip", json!([203, 0, 113, 45])),
    ] {
        let item = if key == "/events" {
            &read_json
        } else {
            &open_json
        };
        let mut item = item.clone();
        *item.pointer_mut(key).unwrap() = bad.clone();
        let page = checks_page(item);
        assert!(
            round_trip("checks", &page.to_string()).is_err(),
            "{key} {bad}"
        );
        assert!(!schema_errors("checks", &page).is_empty(), "{key} {bad}");
    }

    // An item without the new keys, as a page written before them: refused by the schema, which requires every key
    // that is always there; read, and written back with each key `null`, never absent and never 0.
    let added: Vec<&str> = CHECKS_ADDED
        .iter()
        .map(|(k, _)| k.trim_start_matches("items[]."))
        .collect();
    for item in [&open_json, &read_json] {
        let mut item = item.clone();
        for key in &added {
            item.as_object_mut().unwrap().remove(*key);
        }
        let page = checks_page(item);
        assert_eq!(schema_errors("checks", &page).len(), added.len());
        let back: Value =
            serde_json::from_str(&round_trip("checks", &page.to_string()).unwrap()).unwrap();
        for key in &added {
            assert_eq!(back["items"][0].get(*key), Some(&Value::Null), "{key}");
        }
    }
    // A phase that is absent is not read as 0.
    let mut item = open_json.clone();
    item["phases_ms"].as_object_mut().unwrap().remove("tls");
    let back: Value =
        serde_json::from_str(&round_trip("checks", &checks_page(item).to_string()).unwrap())
            .unwrap();
    assert_eq!(back["items"][0]["phases_ms"]["tls"], Value::Null);

    // The schema only adds keys: each key of before keeps its type, and the new ones are the fields above.
    let schema = (DOCUMENTS
        .iter()
        .find(|d| d.name == "checks")
        .unwrap()
        .schema)()
    .to_value();
    let now = keys(&schema);
    for (path, was) in CHECKS_BEFORE {
        assert_eq!(now.get(*path).map(String::as_str), Some(*was), "{path}");
    }
    let added: BTreeSet<(&str, &str)> = now
        .iter()
        .map(|(k, t)| (k.as_str(), t.as_str()))
        .filter(|(k, _)| !CHECKS_BEFORE.iter().any(|(b, _)| b == k))
        .collect();
    // The page has its links, as every document of a GET (docs/spec/api.md#documents).
    let (of_items, of_page): (Vec<(&str, &str)>, Vec<_>) =
        added.iter().partition(|(k, _)| k.starts_with("items[]"));
    assert_eq!(
        of_page,
        [("links", "object"), ("links.self", "null|string")]
    );
    // Each other added key is a field of a check type, or a key of its object.
    let fields: BTreeSet<(&str, &str)> = added
        .iter()
        .filter(|(k, _)| CHECKS_ADDED.iter().any(|(f, _)| f == k))
        .copied()
        .collect();
    assert_eq!(fields, CHECKS_ADDED.iter().copied().collect());
    for (key, _) in &of_items {
        let below = |(f, _): &&(&str, &str)| {
            key.starts_with(&format!("{f}.")) || key.starts_with(&format!("{f}["))
        };
        assert!(
            CHECKS_ADDED.iter().any(|(f, _)| f == key) || CHECKS_ADDED.iter().any(|f| below(&f)),
            "{key}"
        );
    }
    for (key, t) in [
        ("items[].phases_ms.dns", "integer|null"),
        ("items[].phases_ms.tcp", "integer|null"),
        ("items[].phases_ms.tls", "integer|null"),
        ("items[].phases_ms.upgrade", "integer|null"),
    ] {
        assert!(added.contains(&(key, t)), "{key}");
    }
}

// Property: `latest.read.events` of `bigbrotr.relay/1` holds every value of the `events` column of the `read` row it
// comes from: a count above 255 (a relay that sends more than the `limit` of 1 before its `EOSE`) and the largest
// value of the column read and write back unchanged and are valid under the schema, as `null` (no count) does; one
// more than the largest, a negative count, a fraction and a string are refused by the type and by the schema.
// Source of truth: the type of the `events` column of `checks` in docs/spec/data.md#census-tables, parsed here, and
// the values written here by hand.
#[test]
fn read_check_events() {
    let line = spec_line("data.md", "census-tables", "  events ");
    assert!(line.contains(" Nullable(UInt32) "), "{line}");
    // The largest UInt32: 2^32 - 1.
    let largest: u64 = (1 << 32) - 1;
    for events in [json!(256), json!(largest), Value::Null] {
        let doc = relay_with(|d| d["latest"]["read"]["events"] = events.clone())
            .unwrap_or_else(|e| panic!("{events}: {e}"));
        assert_eq!(
            doc.latest.read.unwrap().events.map(u64::from),
            events.as_u64()
        );
    }
    for bad in [json!(largest + 1), json!(-1), json!(1.5), json!("256")] {
        let mut doc: Value = serde_json::from_str(&golden("relay")).unwrap();
        doc["latest"]["read"]["events"] = bad.clone();
        assert!(!schema_errors("relay", &doc).is_empty(), "schema: {bad}");
        assert!(
            serde_json::from_value::<RelayDoc>(doc).is_err(),
            "type: {bad}"
        );
    }
}

/// The section `anchor` of a spec file, up to the next anchor of a section.
fn section(file: &str, anchor: &str) -> String {
    let text = spec(file);
    let start = text
        .find(&format!("<a id=\"{anchor}\"></a>"))
        .unwrap_or_else(|| panic!("{file}#{anchor}"));
    let rest = &text[start + 1..];
    let end = rest.find("\n<a id=").map_or(text.len(), |e| start + 1 + e);
    text[start..end].to_owned()
}

/// The string value of the first line of `text` that starts with `"key": `, read as JSON.
fn quoted_value(text: &str, key: &str) -> String {
    let prefix = format!("\"{key}\": ");
    let line = text
        .lines()
        .map(str::trim_start)
        .find_map(|l| l.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no line {prefix}"));
    line.trim_end_matches(',').to_owned()
}

/// Property: `Cut::cite` writes the one `cite` format of api.md#cut, character for character, with and without
/// `canon_removed` and `canon_old_months`; the command ends with `--as-of <as_of>` only for a question kept per insert day; months that were
/// counted on more than one day have the first and the last one; the slot of a v0.8 question is its `params` as
/// `name value` pairs, or `params none`.
/// Source of truth: the example cut and its `cite` line in the text of api.md#cut, the two `cite` lines of
/// the screens of cli.md#stats, the template `map <canon>[ (removed months <canon_removed>; <n> months by an older one)]` and the table of the denominator slot
/// of api.md#cut.
#[test]
fn cite_format() {
    let text = section("api.md", "cut");
    let cut: Cut = serde_json::from_str(&quoted_value(&text, "cut")).unwrap();
    let line: String = serde_json::from_str(&quoted_value(&text, "cite")).unwrap();
    assert_eq!(
        cut.canon_removed, None,
        "the example keeps no removed month"
    );
    let replication = Cited {
        question: Question::Replication(CountBy::SeenAtAnyTime),
        filter: "2026-11, kinds 1",
        args: "--month 2026-11 --kinds 1",
        oldest_run: None,
        denominator: Denominator::Covered {
            covered: 1301,
            collected: 1482,
            month: Some(202_611),
        },
    };
    assert_eq!(cut.cite(&replication), line);

    let removed = Cut {
        canon_removed: Some(12),
        ..cut.clone()
    };
    let want = line.replace(" · map 14 · ", " · map 14 (removed months 12) · ");
    assert_ne!(want, line);
    assert_eq!(removed.cite(&replication), want);
    let old = |months: &[&str]| months.iter().map(|&m| m.to_owned()).collect::<Vec<_>>();
    let both = Cut {
        canon_old_months: old(&["2026-09", "2026-10"]),
        ..removed
    };
    let want = line.replace(
        " · map 14 · ",
        " · map 14 (removed months 12; 2 months by an older one) · ",
    );
    assert_eq!(both.cite(&replication), want);
    let one = Cut {
        canon_old_months: old(&["2026-09"]),
        ..cut.clone()
    };
    let want = line.replace(" · map 14 · ", " · map 14 (1 month by an older one) · ");
    assert_eq!(one.cite(&replication), want);

    // The citation that the screen of `stats events --cite` ends with, in lines of a terminal.
    let screen = screen_text("stats/events-cite");
    let (_, printed) = screen.split_once("\ncite\n").unwrap();
    let printed = printed.lines().collect::<Vec<&str>>().join(" ");
    let events = Cited {
        question: Question::Events,
        filter: "2026-11-28..2026-11-30, kinds 1",
        args: "--period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
        oldest_run: None,
        denominator: Denominator::Covered {
            covered: 1294,
            collected: 1482,
            month: Some(202_611),
        },
    };
    assert_eq!(printed, cut.cite(&events));

    // A question that keeps only its last state gets 422 for `as_of`, so its command has none.
    for question in [
        Question::Authors,
        Question::Overlap,
        Question::Replication(CountBy::HeldAtLastAudit),
        Question::Replication(CountBy::ContentGroups),
        Question::DeletionCompliance,
        Question::NoHolderLeft,
        Question::SelectiveAbsence,
        Question::RelayReach,
        Question::RelayCensus,
        Question::OneGroup,
    ] {
        let c = cut.cite(&Cited {
            question,
            ..replication
        });
        assert!(!c.contains("--as-of"), "{c}");
        assert!(c.contains(&format!(" · bigbrotr 0.4.0 · {} 2026-11", question.word())));
    }
    for question in [
        Question::Events,
        Question::Cited,
        Question::Delay,
        Question::Deletions,
        Question::Relay,
        Question::ArrivalSpread,
        Question::SpotChecks,
        Question::Zaps,
    ] {
        let c = cut.cite(&Cited {
            question,
            ..replication
        });
        assert!(
            c.ends_with(" --month 2026-11 --kinds 1 --as-of 2026-12-09"),
            "{c}"
        );
    }

    // The denominator `none`, no import, two imports (never a number with a thousands separator), no filter, and
    // counts at their limits.
    let edges = Cut {
        imports: Vec::new(),
        ..cut.clone()
    };
    let overlap = Cited {
        question: Question::Overlap,
        filter: "",
        args: "",
        oldest_run: None,
        denominator: Denominator::None,
    };
    assert_eq!(
        edges.cite(&overlap),
        format!(
            "{} · bigbrotr 0.4.0 · overlap · as of insert day 2026-12-09 · map 14 · imports none · config \
             e67d23e7820c · schema 8 · denominator none · bigbrotr stats overlap",
            cut.source
        )
    );
    let runs = cut.cite(&Cited {
        oldest_run: Some("2026-11-08"),
        ..overlap
    });
    let days = between(&text, "their days are `", "`");
    assert_eq!(days, "as of insert days 2026-11-08 to 2026-12-09");
    assert!(
        runs.contains(&format!(" · overlap · {days} · map 14 · ")),
        "{runs}"
    );
    let two = Cut {
        imports: vec![1, 301],
        ..cut.clone()
    };
    assert!(two.cite(&overlap).contains(" · imports 1, 301 · "));
    for (covered, collected, words) in [
        (0, 0, "relays covered 0 of 0"),
        (999, 1000, "relays covered 999 of 1,000"),
        (
            1_234_567,
            10_000_000,
            "relays covered 1,234,567 of 10,000,000",
        ),
        (
            u64::MAX,
            u64::MAX,
            "relays covered 18,446,744,073,709,551,615 of 18,446,744,073,709,551,615",
        ),
    ] {
        let c = cut.cite(&Cited {
            denominator: Denominator::Covered {
                covered,
                collected,
                month: None,
            },
            ..replication
        });
        assert!(c.contains(&format!(" · {words} · bigbrotr stats ")), "{c}");
    }

    // The slot of the v0.8 questions: the `params` of the answer as `name value` pairs joined as the example of the
    // table joins them, or `params none` for `{}` (the table of api.md#cut).
    let none = params_slot(&NoParams {}).unwrap();
    let min_answers = params_slot(&SpotChecksParams { min_answers: 20 }).unwrap();
    let shares = params_slot(&SelectiveAbsenceParams {
        author_share: 0.9,
        relay_share: 0.1,
    })
    .unwrap();
    let row = text
        .lines()
        .find(|l| l.contains("| the v0.8 questions"))
        .unwrap();
    let clearnet = params_slot(&RelayReachParams {
        days: 30,
        min_checks: 5,
        network: Some(Network::Clearnet),
    })
    .unwrap();
    assert!(row.contains(&format!("(`{min_answers}`; `{clearnet}`)")));
    let software = params_slot(&RelayCensusParams {
        by: CensusFact::Software,
        scope: CensusScope::Answered,
    })
    .unwrap();
    assert!(row.contains(&format!("or `{none}` when `params` is `{{}}`")));
    assert_eq!(shares, "author_share 0.9 · relay_share 0.1");
    assert!(
        cut.cite(&Cited {
            question: Question::SpotChecks,
            filter: "",
            args: "",
            oldest_run: None,
            denominator: Denominator::Params(&min_answers),
        })
        .ends_with(" · schema 8 · min_answers 20 · bigbrotr stats spot-checks --as-of 2026-12-09")
    );

    // Each golden statistics document holds the line that its cut and its question give.
    for (name, cited) in [
        ("stats.events", events),
        ("stats.replication", replication),
        (
            "stats.authors",
            Cited {
                question: Question::Authors,
                filter: "2026-10..2026-11, period month",
                args: "--period month --since 2026-10 --until 2026-11",
                oldest_run: None,
                denominator: Denominator::Covered {
                    covered: 1294,
                    collected: 1482,
                    month: Some(202_611),
                },
            },
        ),
        (
            "stats.cited",
            Cited {
                question: Question::Cited,
                filter: "reference any",
                args: "--reference any",
                oldest_run: None,
                denominator: Denominator::None,
            },
        ),
        (
            "stats.delay",
            Cited {
                question: Question::Delay,
                filter: "2026-11, kinds 1",
                args: "--month 2026-11 --kinds 1",
                oldest_run: None,
                denominator: Denominator::None,
            },
        ),
        (
            "stats.deletions",
            Cited {
                question: Question::Deletions,
                filter: "2026-11",
                args: "--month 2026-11",
                oldest_run: None,
                denominator: Denominator::Covered {
                    covered: 1294,
                    collected: 1482,
                    month: Some(202_611),
                },
            },
        ),
        (
            "stats.overlap",
            Cited {
                question: Question::Overlap,
                filter: "2026-11",
                args: "--month 2026-11",
                oldest_run: None,
                denominator: Denominator::None,
            },
        ),
        (
            "stats.summary",
            Cited {
                question: Question::Summary,
                filter: "events_total, events_month, one_relay_share",
                args: "--name events_total,events_month,one_relay_share",
                oldest_run: None,
                denominator: Denominator::None,
            },
        ),
        (
            "stats.relay",
            Cited {
                question: Question::Relay,
                filter: "wss://relay.example.com 2026-10..2026-11",
                args: "wss://relay.example.com --since 2026-10 --until 2026-11",
                oldest_run: None,
                denominator: Denominator::Covered {
                    covered: 1294,
                    collected: 1482,
                    month: Some(202_611),
                },
            },
        ),
        (
            "stats.arrival_spread",
            Cited {
                question: Question::ArrivalSpread,
                filter: "2026-10..2026-11, kinds 1",
                args: "--since 2026-10 --until 2026-11 --kinds 1",
                oldest_run: None,
                denominator: Denominator::Params(&none),
            },
        ),
        (
            "stats.spot_checks",
            Cited {
                question: Question::SpotChecks,
                filter: "2026-11",
                args: "--month 2026-11",
                oldest_run: None,
                denominator: Denominator::Params(&min_answers),
            },
        ),
        (
            "stats.deletion_compliance",
            Cited {
                question: Question::DeletionCompliance,
                filter: "2026-11",
                args: "--month 2026-11",
                oldest_run: None,
                denominator: Denominator::Params(&none),
            },
        ),
        (
            "stats.no_holder_left",
            Cited {
                question: Question::NoHolderLeft,
                filter: "2026-09..2026-11",
                args: "--since 2026-09 --until 2026-11",
                oldest_run: Some("2026-11-30"),
                denominator: Denominator::Params(&none),
            },
        ),
        (
            "stats.selective_absence",
            Cited {
                question: Question::SelectiveAbsence,
                filter: "2026-11",
                args: "--month 2026-11",
                oldest_run: None,
                denominator: Denominator::Params(&shares),
            },
        ),
        (
            "stats.relay_reach",
            Cited {
                question: Question::RelayReach,
                filter: "2026-11-10..2026-12-09",
                args: "--network clearnet",
                oldest_run: None,
                denominator: Denominator::Params(&clearnet),
            },
        ),
        (
            "stats.relay_census",
            Cited {
                question: Question::RelayCensus,
                filter: "2026-12-08..2026-12-09",
                args: "--since 2026-12-08 --until 2026-12-09 --by software",
                oldest_run: None,
                denominator: Denominator::Params(&software),
            },
        ),
        (
            "stats.one_group",
            Cited {
                question: Question::OneGroup,
                filter: "2026-10..2026-11",
                args: "--since 2026-10 --until 2026-11",
                oldest_run: None,
                denominator: Denominator::Covered {
                    covered: 1294,
                    collected: 1482,
                    month: Some(202_611),
                },
            },
        ),
        (
            "stats.zaps",
            Cited {
                question: Question::Zaps,
                filter: "2026-11, target_type p",
                args: "--month 2026-11 --target-type p",
                oldest_run: None,
                denominator: Denominator::Params(&none),
            },
        ),
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let cut: Cut = serde_json::from_value(doc["cut"].clone()).unwrap();
        assert_eq!(doc["cite"], cut.cite(&cited), "{name}");
    }
}

mod cut {
    use super::*;

    /// Property: the `cite` line of every question starts with the installation that the numbers come from, and
    /// names the day of the cut: with the name and the `npub`, with the one of the two that is there, and with
    /// `unnamed installation` for neither. The questions are those of the statistics documents.
    /// Source of truth: the text of api.md#cut ("`<source>` is") and the example cut there.
    #[test]
    fn cite_names_its_source() {
        let text = section("api.md", "cut");
        let cut: Cut = serde_json::from_str(&quoted_value(&text, "cut")).unwrap();
        assert!(text.contains(
            "`<source>` is `<name> (<npub>)`; with no name it is the `npub`, with no key the name, and with neither \
             the words `unnamed installation`"
        ));
        let (name, npub) = (
            cut.source.name.clone().unwrap(),
            cut.source.npub.clone().unwrap(),
        );
        assert!(npub.starts_with("npub1"));
        let questions = [
            Question::Events,
            Question::Replication(CountBy::SeenAtAnyTime),
            Question::Authors,
            Question::AuthorVolume,
            Question::Cited,
            Question::Delay,
            Question::Deletions,
            Question::Overlap,
            Question::Relay,
            Question::Summary,
            Question::ArrivalSpread,
            Question::SpotChecks,
            Question::DeletionCompliance,
            Question::NoHolderLeft,
            Question::SelectiveAbsence,
            Question::RelayReach,
            Question::RelayCensus,
            Question::OneGroup,
            Question::Zaps,
        ];
        let words: BTreeSet<String> = questions
            .iter()
            .map(|q| q.word().replace('-', "_"))
            .collect();
        let documents: BTreeSet<String> = DOCUMENTS
            .iter()
            .filter_map(|d| d.name.strip_prefix("stats."))
            .map(str::to_owned)
            .collect();
        assert_eq!(words, documents);
        for question in questions {
            for (name, npub, start) in [
                (Some(&name), Some(&npub), format!("{name} ({npub}) · ")),
                (None, Some(&npub), format!("{npub} · ")),
                (Some(&name), None, format!("{name} · ")),
                (None, None, "unnamed installation · ".to_owned()),
            ] {
                let cut = Cut {
                    source: Source {
                        name: name.cloned(),
                        npub: npub.cloned(),
                    },
                    ..cut.clone()
                };
                let line = cut.cite(&Cited {
                    question,
                    filter: "2026-11",
                    args: "--month 2026-11",
                    oldest_run: None,
                    denominator: Denominator::None,
                });
                let rest = line
                    .strip_prefix(&start)
                    .unwrap_or_else(|| panic!("{start}: {line}"));
                let asked = format!("bigbrotr 0.4.0 · {} 2026-11 · ", question.word());
                assert!(rest.starts_with(&asked), "{line}");
                assert!(
                    rest[asked.len()..].starts_with("as of insert day 2026-12-09 · map 14 · "),
                    "{line}"
                );
            }
        }
    }
}

/// The JSON examples of the v0.4 documents in api.md, the golden document in place of the one that shortens its ids:
/// each reads into its type and is written back with the same keys, values and order, and is valid under its schema.
/// Source of truth: the text of api.md.
#[test]
fn v04_examples_of_api_md() {
    for (anchor, command, name) in [
        (
            "res-events",
            "$ curl -s 'http://localhost:7070/v1/events?authors=",
            "events",
        ),
        (
            "counts",
            "$ curl -s 'http://localhost:7070/v1/events/count?kinds=7",
            "count",
        ),
        (
            "counts",
            "$ curl -s 'http://localhost:7070/v1/events/count?kinds=1&%23t=relays",
            "count",
        ),
        (
            "res-relays",
            "$ curl -s 'http://localhost:7070/v1/relays/count?",
            "relay_counts",
        ),
        (
            "res-relay",
            "$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com/-/nip11",
            "nip11",
        ),
        (
            "res-relay",
            "$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com/-/nip11/",
            "nip11_doc",
        ),
        (
            "res-coverage",
            "$ curl -s 'http://localhost:7070/v1/coverage?network=",
            "coverage",
        ),
        (
            "res-coverage",
            "$ curl -s 'http://localhost:7070/v1/coverage?by=month",
            "coverage",
        ),
        (
            "res-stats",
            "$ curl -s 'http://localhost:7070/v1/stats/replication?",
            "stats.replication",
        ),
        (
            "res-stats",
            "$ curl -s 'http://localhost:7070/v1/stats/deletions?",
            "stats.deletions",
        ),
        (
            "res-stats",
            "$ curl -s 'http://localhost:7070/v1/stats/overlap?",
            "stats.overlap",
        ),
    ] {
        let mut text = example("api.md", anchor, command);
        // The example of the events shortens their ids: the golden document has them whole.
        if name == "events" {
            let whole = golden(name);
            fills(&elided(&text), &serde_json::from_str(&whole).unwrap(), name)
                .unwrap_or_else(|e| panic!("{name}: the golden document is not the example: {e}"));
            text = whole;
        }
        // The examples of the statistics leave out their sentence: `core` has it.
        if let Some(question) = QUESTIONS
            .iter()
            .find(|question| name.strip_prefix("stats.") == Some(question.name))
        {
            text = text.replace(
                r#""meaning": "…""#,
                &format!(r#""meaning": {}"#, json!(question.meaning)),
            );
        }
        let back = round_trip(name, &text).unwrap_or_else(|e| panic!("{anchor} {name}: {e}"));
        assert_eq!(
            serde_json::from_str::<Ordered>(&back).unwrap(),
            serde_json::from_str::<Ordered>(&text).unwrap(),
            "{anchor} {name}"
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(schema_errors(name, &value), Vec::<String>::new(), "{name}");
    }

    // The first question of the example of the index is that of the golden document; the example of the summary leaves
    // out the cut and the citation.
    let index = example(
        "api.md",
        "res-stats-index",
        "$ curl -s http://localhost:7070/v1/stats",
    );
    let index = elided(&index.split_whitespace().collect::<Vec<_>>().join(" "));
    fills(
        &index,
        &serde_json::from_str(&golden("stats")).unwrap(),
        "stats",
    )
    .unwrap();
    let summary = example(
        "api.md",
        "res-stats-summary",
        "$ curl -s 'http://localhost:7070/v1/stats/summary?",
    );
    let summary = summary.replace(r#""cut": { … }, "cite": "…", "#, "");
    let summary: Value = serde_json::from_str(&summary).unwrap();
    let mut whole: Value = serde_json::from_str(&golden("stats.summary")).unwrap();
    assert_eq!(whole["meaning"], summary["meaning"]);
    for (field, value) in summary.as_object().unwrap() {
        whole[field] = value.clone();
    }
    assert_eq!(schema_errors("stats.summary", &whole), Vec::<String>::new());
    let back = round_trip("stats.summary", &whole.to_string()).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&back).unwrap(), whole);

    // An item of a page by arrival carries `arrived_ms`; an item of a page by `created_at` has no such key.
    let mut events: Value = serde_json::from_str(&golden("events")).unwrap();
    events["items"][0]["arrived_ms"] = json!(1_796_812_935_104_i64);
    let back: Value =
        serde_json::from_str(&round_trip("events", &events.to_string()).unwrap()).unwrap();
    assert_eq!(back["items"][0]["arrived_ms"], 1_796_812_935_104_i64);
    assert!(back["items"][1].get("arrived_ms").is_none());
    assert_eq!(schema_errors("events", &back), Vec::<String>::new());

    // A count from a statistics table says up to which insert day it is complete and carries the cut; any other count
    // has neither key.
    let mut count: Value = serde_json::from_str(&golden("count")).unwrap();
    assert!(count.get("cut").is_none() && count.get("complete_to").is_none());
    let replication: Value = serde_json::from_str(&golden("stats.replication")).unwrap();
    count["basis"] = json!("statistics");
    count["complete_to"] = replication["complete_to"].clone();
    count["cut"] = replication["cut"].clone();
    let back = round_trip("count", &count.to_string()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&back).unwrap(),
        count,
        "stats count"
    );
    assert_eq!(schema_errors("count", &count), Vec::<String>::new());
    // The groups of a count: each has a day, `null` after the year 9999, or a kind.
    for (by, items) in [
        (
            "day",
            json!([{ "start": "2026-11-28", "count": 9 }, { "start": null, "count": 400 }]),
        ),
        ("kind", json!([{ "kind": 1, "count": 409 }])),
        ("month", json!([])),
    ] {
        let mut groups = count.clone();
        groups["by"] = json!(by);
        groups["items"] = items;
        let back = round_trip("count", &groups.to_string()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&back).unwrap(),
            groups,
            "{by}"
        );
        assert_eq!(
            schema_errors("count", &groups),
            Vec::<String>::new(),
            "{by}"
        );
        groups["by"] = json!("week");
        assert!(round_trip("count", &groups.to_string()).is_err());
    }
    count["cut"]["canon"] = json!("14");
    assert!(round_trip("count", &count.to_string()).is_err());
    assert!(!schema_errors("count", &count).is_empty());

    // The last page of a walk: no item, and a page of each document reads and writes back as it is.
    for name in [
        "events",
        "coverage",
        "stats.events",
        "stats.replication",
        "stats.authors",
        "stats.deletions",
        "stats.overlap",
    ] {
        let mut page: Value = serde_json::from_str(&golden(name)).unwrap();
        page["items"] = json!([]);
        page["next"] = Value::Null;
        let back = round_trip(name, &page.to_string()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            serde_json::from_str::<Value>(&back).unwrap(),
            page,
            "{name}"
        );
        assert_eq!(schema_errors(name, &page), Vec::<String>::new(), "{name}");
    }

    // Each document describes itself in its schema: no flattened part lends it its description.
    let parts = [
        schemars::schema_for!(Page).to_value()["description"].clone(),
        schemars::schema_for!(StatsPage).to_value()["description"].clone(),
        schemars::schema_for!(Complete).to_value()["description"].clone(),
        schemars::schema_for!(Citation).to_value()["description"].clone(),
    ];
    for doc in DOCUMENTS {
        let schema = (doc.schema)().to_value();
        assert!(schema["description"].is_string(), "{}", doc.name);
        assert!(!parts.contains(&schema["description"]), "{}", doc.name);
    }

    // The items of a coverage page are all of one form: a month item among relay items is refused.
    let by_relay = example(
        "api.md",
        "res-coverage",
        "$ curl -s 'http://localhost:7070/v1/coverage?network=",
    );
    let mut mixed: Value = serde_json::from_str(&by_relay).unwrap();
    let month = serde_json::from_str::<Value>(&golden("coverage")).unwrap()["items"][0].clone();
    mixed["items"].as_array_mut().unwrap().push(month);
    assert!(round_trip("coverage", &mixed.to_string()).is_err());
    assert!(!schema_errors("coverage", &mixed).is_empty());
}

/// The paths in `doc` of `name` set to `null`, each named in `missing` with `word`: the document reads, writes them
/// back as `null` (never `0`, never absent) with the same words, and is valid under its schema.
fn null_with_word(name: &str, edit: impl FnOnce(&mut Value), paths: &[&str], word: &str) {
    let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
    edit(&mut doc);
    for path in paths {
        *doc.pointer_mut(path).unwrap() = Value::Null;
        doc["missing"][path.trim_start_matches('/')] = json!(word);
    }
    let back: Value = serde_json::from_str(
        &round_trip(name, &doc.to_string()).unwrap_or_else(|e| panic!("{name}: {e}")),
    )
    .unwrap();
    for path in paths {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let object = back.pointer(parent).unwrap().as_object().unwrap();
        assert_eq!(object.get(key), Some(&Value::Null), "{name}{path}");
        assert_eq!(
            back["missing"][path.trim_start_matches('/')],
            word,
            "{name}{path}"
        );
    }
    assert_eq!(back, doc, "{name}");
    assert_eq!(schema_errors(name, &back), Vec::<String>::new(), "{name}");
}

/// The golden `name` as the answer whose `as_of`, 2026-12-01, is before its current cut (2026-12-09): its
/// cut and its `cite` (with `cited`, `denominator none` for `relay` by the table of api.md#cut) name that day,
/// `paths` are `null`, and `missing` is the object `missing`, its words in the order of the fields. The text that
/// the type prints reads and prints the same bytes, keeps the order of `missing`, holds each path as `null` (never
/// `0`, never absent) with `not_kept_per_insert_day`, and is valid under its schema.
fn last_state_null(name: &str, cited: &Cited<'_>, paths: &[&str], missing: &str) {
    let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
    assert_eq!(
        doc["missing"],
        json!({}),
        "{name}: the golden misses nothing"
    );
    doc["cut"]["as_of"] = json!("2026-12-01");
    let cut: Cut = serde_json::from_value(doc["cut"].clone()).unwrap();
    doc["cite"] = json!(cut.cite(cited));
    for path in paths {
        *doc.pointer_mut(path).unwrap() = Value::Null;
    }
    // `Value` sorts the keys of an object: `missing` goes in as text, in its own order.
    let one_line = doc
        .to_string()
        .replace(r#""missing":{}"#, &format!(r#""missing":{missing}"#));
    let text = printed(name, &one_line, true).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        printed(name, &text, true).unwrap(),
        text,
        "{name}: parse then print changed the bytes"
    );
    let Ordered::Object(keys) = serde_json::from_str::<Ordered>(&text).unwrap() else {
        panic!("{name}: not an object")
    };
    let printed_missing = keys.into_iter().find(|(k, _)| k == "missing").unwrap().1;
    assert_eq!(
        printed_missing,
        serde_json::from_str::<Ordered>(missing).unwrap(),
        "{name}: the words of missing, in their order"
    );
    let back: Value = serde_json::from_str(&text).unwrap();
    for path in paths {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let object = back.pointer(parent).unwrap().as_object().unwrap();
        assert_eq!(object.get(key), Some(&Value::Null), "{name}{path}");
        assert_eq!(
            back["missing"][&path[1..]],
            "not_kept_per_insert_day",
            "{name}{path}"
        );
    }
    assert_eq!(schema_errors(name, &back), Vec::<String>::new(), "{name}");
}

/// Property: every count of `AuthorDoc`, `CoverageDoc` and the statistics documents that the spec allows to be
/// unknown is `null` with a reason, never `0`. Source of truth, each with its reason:
/// - api.md#res-author: `seen`, `expected` and `share` of a `relay_list` row are `null` with `reason`
///   (`not_declared_for_writes`, `not_collected`, `over_budget`), or `0`, `0` and `null` with `reason` (`no_events`, `not_recorded`,
///   `removed`, `not_covered`, `below_retention`), by the reason table; `follows` and `relay_list` are `null` when no
///   kind 3 or 10002 is stored at `full` or `lean`, `found_on` needs provenance `all`, `events` and `kinds` a closed
///   insert day: `missing` names them (api.md#conventions).
/// - api.md#cut: `seen_on_no_other` and `overlap` of `stats relay` are `null` in an answer whose `as_of` is before the
///   current cut, named `not_kept_per_insert_day` (the `missing` of the example of api.md#cut), and the `relay` slot of
///   its `cite` is `denominator none`; so are `targets` and `marked` of `deletions` for a day that has no count.
/// - api.md#res-events, api.md#counts: `items` and `count` are `null` when every kind of the filter is at `skip`,
///   named `not_collected`.
/// - api.md#res-coverage: `CoverageDoc` has no count that can be `null`: a relay that was never asked counts in
///   `not_asked`, and the five words add up to `relays_collected`, so no unknown relay hides as a 0;
///   `weighted_share`, a ratio, is `null` when the collected relays had no events (statistics.md#coverage).
#[test]
fn unknown_is_never_zero() {
    // The outbox check: a count of 0 or `null` and a `null` share come only with the reason that the table gives.
    let author: Value = serde_json::from_str(&golden("author")).unwrap();
    let row = |i: usize, edit: &dyn Fn(&mut Value)| {
        let mut doc = author.clone();
        edit(&mut doc["relay_list"][i]);
        round_trip("author", &doc.to_string())
    };
    for i in 0..3 {
        assert!(row(i, &|_| {}).is_ok(), "row {i} of the golden author");
    }
    let refused: [(usize, &str, Value); 13] = [
        // A covered relay with no reason: 0 events expected is never a bare 0.
        (0, "/expected", json!(0)),
        (0, "/seen", json!(null)),
        (0, "/share", json!(null)),
        (0, "/reason", json!("not_covered")),
        // More seen than expected, or a share past 1.
        (0, "/seen", json!(62)),
        (0, "/share", json!(5.0)),
        // A `read` relay is never counted, and only a `read` relay is `not_declared_for_writes`.
        (1, "/seen", json!(0)),
        (1, "/reason", json!(null)),
        (1, "/reason", json!("not_collected")),
        (0, "/reason", json!("not_declared_for_writes")),
        // A relay whose events were not covered has counts of 0, never null, and no share.
        (2, "/expected", json!(null)),
        (2, "/share", json!(0.0)),
        (2, "/reason", json!(null)),
    ];
    for (i, path, value) in refused {
        let err = row(i, &|r| *r.pointer_mut(path).unwrap() = value.clone()).unwrap_err();
        assert!(
            err.to_string().contains("with the reason"),
            "{i}{path}: {err}"
        );
    }
    // Each reason with the counts it allows reads and validates.
    for (marker, seen, expected, share, reason) in [
        (
            "write",
            json!(null),
            json!(null),
            json!(null),
            json!("not_collected"),
        ),
        (
            "",
            json!(null),
            json!(null),
            json!(null),
            json!("over_budget"),
        ),
        ("", json!(0), json!(0), json!(null), json!("no_events")),
        ("", json!(0), json!(0), json!(null), json!("not_recorded")),
        ("write", json!(0), json!(0), json!(null), json!("removed")),
        (
            "write",
            json!(0),
            json!(0),
            json!(null),
            json!("below_retention"),
        ),
        ("", json!(0), json!(12), json!(0.0), json!(null)),
    ] {
        let mut doc = author.clone();
        doc["relay_list"][2] = json!({ "relay": "wss://paid.example.net", "marker": marker, "seen": seen,
            "expected": expected, "share": share, "reason": reason, "declared_since": null });
        let back =
            round_trip("author", &doc.to_string()).unwrap_or_else(|e| panic!("{reason}: {e}"));
        assert_eq!(serde_json::from_str::<Value>(&back).unwrap(), doc);
        assert_eq!(
            schema_errors("author", &doc),
            Vec::<String>::new(),
            "{reason}"
        );
    }

    // The counts of a document that are `null` with their word in `missing`.
    null_with_word(
        "author",
        |_| {},
        &["/follows", "/relay_list"],
        "not_measured",
    );
    null_with_word("author", |_| {}, &["/found_on"], "not_recorded");
    null_with_word("author", |_| {}, &["/events", "/kinds"], "not_measured");
    null_with_word(
        "events",
        |d| {
            d["skipped_kinds"] = json!([20001]);
            d["next"] = Value::Null;
        },
        &["/items"],
        "not_collected",
    );
    null_with_word(
        "count",
        |d| d["skipped_kinds"] = json!([20001]),
        &["/count"],
        "not_collected",
    );
    // The parts of an earlier day that no table has: a day of `deletion_log` with no row, and what keeps its last state.
    last_state_null(
        "stats.deletions",
        &Cited {
            question: Question::Deletions,
            filter: "2026-11",
            args: "--month 2026-11",
            oldest_run: None,
            denominator: Denominator::Covered {
                covered: 1294,
                collected: 1482,
                month: Some(202_611),
            },
        },
        &["/targets", "/marked"],
        r#"{"targets": "not_kept_per_insert_day", "marked": "not_kept_per_insert_day"}"#,
    );
    last_state_null(
        "stats.relay",
        &Cited {
            question: Question::Relay,
            filter: "wss://relay.example.com 2026-10..2026-11",
            args: "wss://relay.example.com --since 2026-10 --until 2026-11",
            oldest_run: None,
            denominator: Denominator::None,
        },
        &["/seen_on_no_other", "/overlap"],
        between(&section("api.md", "cut"), "`\"missing\": ", "`"),
    );
    // A word outside the closed list is refused.
    let mut deletions: Value = serde_json::from_str(&golden("stats.deletions")).unwrap();
    deletions["targets"] = Value::Null;
    deletions["missing"]["targets"] = json!("not_kept");
    assert!(round_trip("stats.deletions", &deletions.to_string()).is_err());
    assert!(!schema_errors("stats.deletions", &deletions).is_empty());

    // Coverage by month: the five words add up to the collected relays, so a relay never asked is never left out.
    let coverage: Value = serde_json::from_str(&golden("coverage")).unwrap();
    for (path, value) in [
        ("/items/0/not_asked", 0),
        ("/items/0/relays_collected", 1481),
        ("/items/0/partial", 93),
    ] {
        let mut bad = coverage.clone();
        *bad.pointer_mut(path).unwrap() = json!(value);
        let err = round_trip("coverage", &bad.to_string()).unwrap_err();
        assert!(!err.to_string().is_empty(), "{path}");
    }
    let mut huge = coverage.clone();
    huge["items"][0]["refused"] = json!(u64::MAX);
    assert!(round_trip("coverage", &huge.to_string()).is_err());
    // A sum past u64 never equals a total, not even u64::MAX.
    let mut past = coverage.clone();
    for (key, value) in [
        ("relays_collected", u64::MAX),
        ("relays_covered", u64::MAX),
        ("partial", 1),
        ("refused", 0),
        ("paused", 0),
        ("not_asked", 0),
    ] {
        past["items"][0][key] = json!(value);
    }
    assert!(round_trip("coverage", &past.to_string()).is_err());
    let counts: MonthRelayCounts = serde_json::from_value(past["items"][0].clone()).unwrap();
    assert!(matches!(
        MonthRelays::try_from(counts),
        Err(CountError::Sum {
            total: "relays_collected",
            want: u64::MAX,
            sum: None,
            ..
        })
    ));
    // A ratio with no weight is `null`, never 0, in each place that carries one.
    for (name, path) in [
        ("coverage", "/items/0/weighted_share"),
        ("stats.events", "/coverage/0/weighted_share"),
        ("stats.replication", "/coverage/0/weighted_share"),
        ("stats.authors", "/coverage/1/weighted_share"),
        ("stats.relay", "/seen_on_no_other/0/weighted_share"),
    ] {
        let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
        *doc.pointer_mut(path).unwrap() = Value::Null;
        let back: Value =
            serde_json::from_str(&round_trip(name, &doc.to_string()).unwrap()).unwrap();
        assert_eq!(back.pointer(path), Some(&Value::Null), "{name}{path}");
        assert_eq!(schema_errors(name, &back), Vec::<String>::new(), "{name}");
    }
}

/// The JSON of a spec example with its elisions as wildcards: an elided value (`{ … }`, `"…"`) is the string `…`, and
/// an array that ends with `, …` ends with the string `…`.
fn elided(text: &str) -> Ordered {
    let text = text
        .replace("{ … }", "\"…\"")
        .replace(", … ]", ", \"…\" ]")
        .replace(", …]", ", \"…\"]");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// `fixture` is the example `spec` with its elisions filled: the same keys in the same order and the same values; an
/// elided value matches any value, a text with `…` inside matches a text with the same start and end, and an array that
/// ends with `…` matches an array that starts with its other items.
fn fills(spec: &Ordered, fixture: &Ordered, at: &str) -> Result<(), String> {
    let wildcard = |o: &Ordered| matches!(o, Ordered::Leaf(Value::String(s)) if s == "…");
    match (spec, fixture) {
        (s, _) if wildcard(s) => Ok(()),
        (Ordered::Array(s), Ordered::Array(f)) => {
            let (items, open) = match s.split_last() {
                Some((last, rest)) if wildcard(last) => (rest, true),
                _ => (&s[..], false),
            };
            if f.len() < items.len() || (!open && f.len() != items.len()) {
                return Err(format!("{at}: {} items, not {}", f.len(), items.len()));
            }
            for (i, (a, b)) in items.iter().zip(f).enumerate() {
                fills(a, b, &format!("{at}[{i}]"))?;
            }
            Ok(())
        }
        (Ordered::Object(s), Ordered::Object(f)) => {
            let names =
                |o: &[(String, Ordered)]| o.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
            if names(s) != names(f) {
                return Err(format!("{at}: keys {:?}, not {:?}", names(f), names(s)));
            }
            for ((k, a), (_, b)) in s.iter().zip(f) {
                fills(a, b, &format!("{at}.{k}"))?;
            }
            Ok(())
        }
        (s, f) if s == f => Ok(()),
        (Ordered::Leaf(Value::String(s)), Ordered::Leaf(Value::String(f)))
            if s.split_once('…').is_some_and(|(start, end)| {
                f.len() >= start.len() + end.len() && f.starts_with(start) && f.ends_with(end)
            }) =>
        {
            Ok(())
        }
        (s, f) => Err(format!("{at}: {f:?}, not {s:?}")),
    }
}

/// The text of `json` read into the type of `name` and written back: the same keys, values and order, and valid under
/// its schema.
fn reads_back(name: &str, json: &str) {
    let back = round_trip(name, json).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::from_str::<Ordered>(&back).unwrap(),
        serde_json::from_str::<Ordered>(json).unwrap(),
        "{name}: keys, values and order"
    );
    let value: Value = serde_json::from_str(json).unwrap();
    assert_eq!(schema_errors(name, &value), Vec::<String>::new(), "{name}");
}

/// The inline JSON of a spec section that follows `marker` up to the closing backtick.
fn inline(file: &str, anchor: &str, marker: &str) -> String {
    let text = section(file, anchor);
    let start = text.find(marker).unwrap_or_else(|| panic!("{marker}")) + marker.len();
    text[start..start + text[start..].find('`').unwrap()].to_owned()
}

/// Property: the JSON examples of the v0.5 fields in the specification read into their types and are written back
/// with the same keys in the same order, and are valid under the schemas: the documents of api.md#res-event,
/// #res-event-relays, #res-relays, #res-relay and #res-stats (`stats.relay`, `stats.delay`, `count_by`
/// `held_at_last_audit`), the absent items of #res-event-relays with each of their three proofs (a retention proof
/// with another cause is refused), and the excerpt of `bigbrotr.relay/1` in census.md#reading, whose keys come back in
/// its order with the same values. Source of truth: the text of api.md and census.md. The golden documents are these
/// examples with their elisions filled (`fills` checks each against its example), so a golden file that drifts from the
/// text fails here.
#[test]
fn v05_examples_round_trip() {
    for (anchor, command, name) in [
        (
            "res-event",
            "$ curl -si http://localhost:7070/v1/events/note1",
            "event",
        ),
        (
            "res-event-relays",
            "$ curl -s 'http://localhost:7070/v1/events/9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b/relays?presence=absent,unknown&limit=3'",
            "event_relays",
        ),
        (
            "res-relays",
            "$ curl -s 'http://localhost:7070/v1/relays?scope=known",
            "relays",
        ),
        (
            "res-relay",
            "$ curl -s http://localhost:7070/v1/relays/wss/relay.example.com",
            "relay",
        ),
        (
            "res-stats",
            "$ curl -s 'http://localhost:7070/v1/stats/relays/",
            "stats.relay",
        ),
        (
            "res-stats",
            "$ curl -s 'http://localhost:7070/v1/stats/delay?",
            "stats.delay",
        ),
    ] {
        let text = example("api.md", anchor, command);
        // The event example has the HTTP head before its body.
        let json = &text[text.find('{').unwrap()..];
        let fixture = golden(name);
        if let Err(e) = fills(
            &elided(json),
            &serde_json::from_str(&fixture).unwrap(),
            name,
        ) {
            panic!("{name}: the golden document is not the example of api.md#{anchor}: {e}");
        }
        reads_back(name, &fixture);
    }

    // Each word of `count_by`, `held_at_last_audit` of v0.5 among them.
    let replication = golden("stats.replication");
    let default = r#""count_by": "seen_at_any_time""#;
    assert!(replication.contains(default));
    for word in ["seen_at_any_time", "held_at_last_audit", "content_groups"] {
        let text = replication.replace(default, &format!(r#""count_by": "{word}""#));
        reads_back("stats.replication", &text);
    }

    // The absent items: a proof by a session, by a transition with its cause, and by a retention horizon.
    let page: Value = serde_json::from_str(&golden("event_relays")).unwrap();
    let mut items: Vec<Value> = page["items"].as_array().unwrap().clone();
    items.retain(|i| i["presence"] == "absent");
    let below = inline("api.md", "res-event-relays", "A retention proof: `");
    items.push(serde_json::from_str(&below).unwrap());
    let mut proofs = BTreeSet::new();
    for item in &items {
        let mut one = page.clone();
        one["items"] = json!([item]);
        let back = round_trip("event_relays", &one.to_string()).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&back).unwrap(), one);
        assert_eq!(schema_errors("event_relays", &one), Vec::<String>::new());
        let read: EventRelay = serde_json::from_value(item.clone()).unwrap();
        proofs.insert(match read.proof.unwrap() {
            Proof::Session(_) => "session",
            Proof::Transition(_) => "transition",
            Proof::Retention(_) => "retention",
        });
    }
    assert_eq!(
        proofs,
        BTreeSet::from(["session", "transition", "retention"])
    );
    // A retention proof has the cause `retention` and no other.
    assert!(below.contains(r#""cause":"retention""#));
    let other = below.replace(r#""cause":"retention""#, r#""cause":"unexplained""#);
    assert!(
        serde_json::from_str::<EventRelay>(&other).is_err(),
        "{other}"
    );

    // census.md#reading: an excerpt of the relay document. Its keys, set in the golden relay, come back in its order
    // with the same values.
    let reading = section("census.md", "reading");
    let block = &reading[reading.find("```json\n").unwrap() + 8..];
    let excerpt = &block[..block.find("\n```").unwrap()];
    let Ordered::Object(want) = serde_json::from_str::<Ordered>(excerpt).unwrap() else {
        panic!("the excerpt is an object")
    };
    let mut doc: Value = serde_json::from_str(&golden("relay")).unwrap();
    for (key, value) in serde_json::from_str::<Value>(excerpt)
        .unwrap()
        .as_object()
        .unwrap()
    {
        doc[key] = value.clone();
    }
    let back = round_trip("relay", &doc.to_string()).unwrap();
    let Ordered::Object(got) = serde_json::from_str::<Ordered>(&back).unwrap() else {
        panic!("the relay is an object")
    };
    let got: Vec<(String, Ordered)> = got
        .into_iter()
        .filter(|(k, _)| want.iter().any(|(w, _)| w == k))
        .collect();
    assert_eq!(got, want, "census.md#reading");
    assert_eq!(schema_errors("relay", &doc), Vec::<String>::new());
}

/// The counts of a removal by cause, `unexplained` and the rest given.
fn gone(rest: u32, unexplained: u32) -> GoneByCause {
    let n = u64::from(rest);
    GoneByCause {
        retention: n,
        superseded: n,
        deleted: Some(n),
        expired: n,
        unexplained: u64::from(unexplained),
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..proptest::prelude::ProptestConfig::default()
    })]

    /// Property: `Removals::new` gives `unexplained_share` null when `audited` is 0 and `unexplained / audited` for
    /// any other `audited`, keeps every count, and its document reads back with the same counts and a share exactly
    /// when `audited` is above 0, valid under the schema of `relays/1`.
    /// Source of truth: docs/spec/api.md#res-relays ("With `audited` 0 ... `unexplained_share` is `null`") and the
    /// division of the counts, made here in f64 from u32, where it is exact.
    #[test]
    fn removals_share(
        rest in proptest::prelude::any::<u32>(),
        unexplained in proptest::prelude::any::<u32>(),
        back in proptest::prelude::any::<u32>(),
        audited in proptest::prop_oneof![proptest::strategy::Just(0u32), proptest::prelude::any::<u32>()],
    ) {
        let r = Removals::new("2026-11".to_owned(), &gone(rest, unexplained), u64::from(back), u64::from(audited));
        let want = (audited > 0).then(|| f64::from(unexplained) / f64::from(audited));
        proptest::prop_assert_eq!(r.unexplained_share, want);
        proptest::prop_assert_eq!(
            (r.retention, r.expired, r.unexplained, r.back, r.audited),
            (u64::from(rest), u64::from(rest), u64::from(unexplained), u64::from(back), u64::from(audited))
        );
        let value = serde_json::to_value(&r).unwrap();
        proptest::prop_assert_eq!(value["unexplained_share"].is_null(), audited == 0);
        let read: Removals = serde_json::from_value(value.clone()).unwrap();
        proptest::prop_assert_eq!((read.unexplained, read.audited), (r.unexplained, r.audited));
        let mut relays: Value = serde_json::from_str(&golden("relays")).unwrap();
        relays["items"][0]["removals"] = value;
        proptest::prop_assert_eq!(schema_errors("relays", &relays), Vec::<String>::new());
    }
}

/// Property: a removals object whose share does not fit `audited` is refused by the type, as `Removals::new` never
/// builds one: a share with `audited` 0, no share with `audited` above 0, a negative share; the largest counts give a
/// share. Source of truth: docs/spec/api.md#res-relays and the values written here.
#[test]
fn removals_refused() {
    let relay: Value = serde_json::from_str(&golden("relay")).unwrap();
    let removals = relay["collection"]["removals"].clone();
    assert!(serde_json::from_value::<Removals>(removals.clone()).is_ok());
    for (audited, share) in [
        (json!(0), json!(0.0)),
        (json!(0), json!(0.5)),
        (json!(1_220_400), Value::Null),
        (json!(1_220_400), json!(-0.000092)),
    ] {
        let mut bad = removals.clone();
        bad["audited"] = audited.clone();
        bad["unexplained_share"] = share.clone();
        assert!(
            serde_json::from_value::<Removals>(bad.clone()).is_err(),
            "{audited} {share}"
        );
        let mut doc = relay.clone();
        doc["collection"]["removals"] = bad;
        assert!(round_trip("relay", &doc.to_string()).is_err());
    }
    // A relay that was never audited: "not_audited", no share.
    let mut none = removals.clone();
    none["audited"] = json!(0);
    none["unexplained_share"] = Value::Null;
    assert!(serde_json::from_value::<Removals>(none).is_ok());
    // Every count at its limit, `unexplained` above `audited` (a paged relay's spot checks add `gone` rows): a share,
    // never a panic.
    let all = Removals::new("2026-11".into(), &gone(u32::MAX, u32::MAX), u64::MAX, 1);
    assert_eq!(all.unexplained_share, Some(f64::from(u32::MAX)));
    let largest = Removals::new(
        "2026-11".into(),
        &GoneByCause {
            unexplained: u64::MAX,
            ..gone(0, 0)
        },
        0,
        u64::MAX,
    );
    assert_eq!(largest.unexplained_share, Some(1.0));
}

/// The words of a schema of a unit enum, in the order of its variants; a schema whose variants have descriptions
/// lists the variants without one first.
fn words_of<T: schemars::JsonSchema>() -> Vec<String> {
    let schema = schemars::schema_for!(T).to_value();
    let whole = std::slice::from_ref(&schema);
    schema["oneOf"]
        .as_array()
        .map_or(whole, Vec::as_slice)
        .iter()
        .flat_map(|part| match &part["enum"] {
            Value::Array(words) => words.clone(),
            _ => vec![part["const"].clone()],
        })
        .map(|w| w.as_str().unwrap_or_else(|| panic!("{schema}")).to_owned())
        .collect()
}

/// Property: `RemovalCause` serializes to exactly the five words of docs/spec/statistics.md#removal-causes in the order
/// of its rule, and `Late` to the four words of `late` in docs/spec/api.md#res-stats; each word reads back as its
/// variant; the counts by cause of `gone_by_cause` and of `removals` have the same five keys in the same order.
/// Source of truth: the cause table of statistics.md#removal-causes and the row of `/v1/stats/delay` in the table of
/// api.md#res-stats, parsed here.
#[test]
fn cause_and_late_words() {
    let table = section("statistics.md", "removal-causes");
    let causes: Vec<String> = table
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .map(|l| l[..l.find('`').unwrap()].to_owned())
        .collect();
    assert_eq!(causes.len(), 5, "{causes:?}");
    assert_eq!(words_of::<RemovalCause>(), causes);
    for word in &causes {
        let cause: RemovalCause = serde_json::from_value(json!(word)).unwrap();
        assert_eq!(serde_json::to_value(cause).unwrap(), json!(word));
    }

    let row = section("api.md", "res-stats")
        .lines()
        .find(|l| l.starts_with("| `/v1/stats/delay` |"))
        .unwrap()
        .to_owned();
    let late: Vec<String> = between(&row, "`late` (", ")")
        .split(", ")
        .map(|w| w.trim_matches('`').to_owned())
        .collect();
    assert_eq!(late, ["no", "unclassified", "sync", "backdated"]);
    assert_eq!(words_of::<Late>(), late);
    for word in &late {
        let l: Late = serde_json::from_value(json!(word)).unwrap();
        assert_eq!(serde_json::to_value(l).unwrap(), json!(word));
    }
    assert!(serde_json::from_value::<Late>(json!("late")).is_err());
    assert!(serde_json::from_value::<RemovalCause>(json!("lost")).is_err());

    // The counts by cause, in the order of the rule; the order is read from the text that each type writes.
    let causes_in = |text: String| -> Vec<String> {
        let Ordered::Object(fields) = serde_json::from_str::<Ordered>(&text).unwrap() else {
            panic!("{text}")
        };
        fields
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| causes.contains(k))
            .collect()
    };
    let by_cause = serde_json::to_string(&gone(0, 1)).unwrap();
    assert_eq!(causes_in(by_cause), causes);
    let removals = Removals::new("2026-11".into(), &gone(0, 1), 0, 1);
    assert_eq!(causes_in(serde_json::to_string(&removals).unwrap()), causes);
}

/// The fields of an item of the checks page after `ms` and before `at_ms`, in their order.
const ITEM_FIELDS: &[&str] = &[
    "family",
    "ip",
    "cdn",
    "phases_ms",
    "events",
    "probe_event",
    "probe_age_s",
    "software",
    "version",
    "declared_nips",
    "limitation",
    "retention",
    "conformance_errors",
    "rule_version",
    "http_status",
    "server",
    "a",
    "aaaa",
    "verify",
    "not_after_ms",
    "issuer",
    "asn",
    "as_org",
    "prefix",
    "edge",
    "country",
];

/// Property: the entries of `latest` that v0.5 fills read and write back with their keys in order and are valid under
/// the schema: the three facts of the write probe, a check that is not `ok` with its reason, `net` with `edge` and
/// `geo` with `country` null and `cdn` behind a CDN; `limitation` and a `retention` entry keep the keys that the relay
/// states and no other, a stated `null` of `time` kept; an item of the checks page of each check type carries its
/// fields with the names of `latest` and `null` for every other field; a delay bucket has the bounds of a log2 bucket;
/// a value of another type or outside its words is refused by the type and by the schema.
/// Source of truth: api.md#res-relay, census.md#check-result, census.md#write-probe, census.md#geo,
/// census.md#nip11-rules and statistics.md#delay-first, and the values written here by hand.
#[test]
fn v05_check_fields() {
    let id = "5c1e88a0f3b6d2e4a7c9b1d3e5f7a9c0b2d4e6f8a0c2e4f6a8b0d2e4f6a8a0b2";
    let latest = format!(
        r#"{{"open": null, "read": null,
        "write": {{
          "retained": {{"at_ms": 1796824800000, "status": "ok", "ms": null, "probe_event": "{id}",
                        "probe_age_s": 86390}},
          "accepted": {{"at_ms": 1796824801000, "status": "ok", "reason": "after-auth", "ms": 212,
                        "probe_event": "{id}", "probe_age_s": null}},
          "stored": {{"at_ms": 1796824802000, "status": "fail", "reason": "missing", "reason_text": "not served",
                      "ms": null, "probe_event": "{id}", "probe_age_s": null}} }},
        "nip11": {{"at_ms": 1796824803000, "status": "fail", "reason": "http", "reason_text": "HTTP 404",
                   "software": null, "version": null, "declared_nips": null, "limitation": null, "retention": null,
                   "conformance_errors": [], "rule_version": 1}},
        "ssl": {{"at_ms": 1796817641000, "status": "fail", "reason": "tls", "reason_text": "expired",
                 "verify": "expired", "not_after_ms": 1796000000000, "issuer": "Let's Encrypt"}},
        "dns": {{"at_ms": 1796817641000, "status": "ok", "a": ["104.16.0.1"], "aaaa": []}},
        "http": {{"at_ms": 1796817641000, "status": "ok", "http_status": 101, "server": "cloudflare"}},
        "net": {{"at_ms": 1796817641000, "status": "ok", "ip": "104.16.0.1", "asn": 13335,
                 "as_org": "Cloudflare, Inc.", "prefix": "104.16.0.0/13", "edge": true}},
        "geo": {{"at_ms": 1796817641000, "status": "ok", "ip": "104.16.0.1", "country": null,
                 "cdn": "cloudflare"}} }}"#
    );
    let schema = (DOCUMENTS.iter().find(|d| d.name == "relay").unwrap().schema)().to_value();
    let valid = |def: &str, value: &Value| {
        let mut errors = Vec::new();
        validate(&schema, &schema["$defs"][def], value, def, &mut errors);
        errors
    };
    let back = through::<bigbrotr_core::doc::Latest>(&latest, false).unwrap();
    assert_eq!(
        serde_json::from_str::<Ordered>(&back).unwrap(),
        serde_json::from_str::<Ordered>(&latest).unwrap()
    );
    let value: Value = serde_json::from_str(&latest).unwrap();
    assert_eq!(valid("Latest", &value), Vec::<String>::new());
    // The facts of an address and of a certificate that are not stored yet are null, never false or 0.
    let mut unknown = value.clone();
    for path in [
        "/net/asn",
        "/net/as_org",
        "/net/prefix",
        "/net/edge",
        "/ssl/verify",
        "/ssl/not_after_ms",
        "/ssl/issuer",
    ] {
        *unknown.pointer_mut(path).unwrap() = Value::Null;
    }
    let read: bigbrotr_core::doc::Latest = serde_json::from_value(unknown.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), unknown);
    assert_eq!(valid("Latest", &unknown), Vec::<String>::new());
    // The relay document with these entries reads too, and the probe off gives `write` null.
    let mut relay: Value = serde_json::from_str(&golden("relay")).unwrap();
    relay["latest"] = value.clone();
    assert!(round_trip("relay", &relay.to_string()).is_ok());
    for (path, bad) in [
        ("/net/edge", json!("cloudflare")),
        ("/net/asn", json!(-1)),
        ("/geo/country", json!(49)),
        ("/write/retained/probe_age_s", json!(-1)),
        ("/write/accepted/status", json!("accepted")),
    ] {
        let mut v = value.clone();
        *v.pointer_mut(path).unwrap() = bad.clone();
        assert!(
            serde_json::from_value::<bigbrotr_core::doc::Latest>(v.clone()).is_err(),
            "{path} {bad}"
        );
        assert!(!valid("Latest", &v).is_empty(), "{path} {bad}");
    }

    // `limitation` and `retention` as the relay states them: every extracted field in its order, none, and one.
    for text in [
        r#"{"max_limit": 500, "max_message_length": 131072, "max_subscriptions": 20, "max_event_tags": 100,
            "max_content_length": 8196, "min_pow_difficulty": 0, "auth_required": false, "payment_required": true,
            "restricted_writes": false, "created_at_lower_limit": 94608000, "created_at_upper_limit": 900}"#,
        r#"{}"#,
        r#"{"payment_required": true}"#,
    ] {
        let back = through::<bigbrotr_core::doc::Limitation>(text, false).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&back).unwrap(),
            serde_json::from_str::<Ordered>(text).unwrap(),
            "{text}"
        );
        assert_eq!(
            valid("Limitation", &serde_json::from_str(text).unwrap()),
            Vec::<String>::new()
        );
    }
    for text in [
        r#"{"kinds": [0, 1, [5, 7], [40, 49]], "time": 3600}"#,
        r#"{"kinds": [[40000, 49999]], "time": null}"#,
        r#"{"count": 1000}"#,
        r#"{"time": 3600, "count": null}"#,
        r#"{}"#,
    ] {
        let back = through::<bigbrotr_core::doc::RetentionEntry>(text, false).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&back).unwrap(),
            serde_json::from_str::<Ordered>(text).unwrap(),
            "{text}"
        );
        assert_eq!(
            valid("RetentionEntry", &serde_json::from_str(text).unwrap()),
            Vec::<String>::new()
        );
    }
    for bad in [json!({"max_limit": -1}), json!({"auth_required": "no"})] {
        assert!(serde_json::from_value::<bigbrotr_core::doc::Limitation>(bad.clone()).is_err());
        assert!(!valid("Limitation", &bad).is_empty(), "{bad}");
    }
    for bad in [
        json!({"time": -1}),
        json!({"kinds": [[1, 2, 3]]}),
        json!({"kinds": null}),
    ] {
        assert!(serde_json::from_value::<bigbrotr_core::doc::RetentionEntry>(bad.clone()).is_err());
        assert!(!valid("RetentionEntry", &bad).is_empty(), "{bad}");
    }

    // An item of the checks page of each type: its fields, `null` for every other field.
    let typed: [(&str, Value); 11] = [
        (
            "open",
            json!({"family": "v6", "ip": "2001:db8::45", "cdn": null,
            "phases_ms": {"dns": 4, "tcp": 30, "tls": 41, "upgrade": 20}}),
        ),
        ("read", json!({"events": 0})),
        ("write", json!({"probe_event": id, "probe_age_s": null})),
        ("stored", json!({"probe_event": id, "probe_age_s": null})),
        ("retained", json!({"probe_event": id, "probe_age_s": 86390})),
        (
            "nip11",
            json!({"software": "strfry", "version": "1.0.4", "declared_nips": [1, 11, 77],
            "limitation": {"max_limit": 500}, "retention": [{"kinds": [1], "time": null}],
            "conformance_errors": ["cors", "type:limitation.max_limit"], "rule_version": 1}),
        ),
        (
            "http",
            json!({"http_status": 101, "server": "nginx/1.26.2"}),
        ),
        ("dns", json!({"a": ["203.0.113.45"], "aaaa": []})),
        (
            "ssl",
            json!({"verify": "ok", "not_after_ms": 1_801_180_799_000_i64, "issuer": "Let's Encrypt"}),
        ),
        (
            "net",
            json!({"ip": "203.0.113.45", "asn": 24940, "as_org": "Hetzner Online GmbH",
            "prefix": "203.0.113.0/24", "edge": false}),
        ),
        (
            "geo",
            json!({"ip": "203.0.113.45", "country": "DE", "cdn": null}),
        ),
    ];
    let mut kinds = BTreeSet::new();
    for (kind, fields) in &typed {
        let mut text = format!(r#"{{"type": "{kind}", "round": 1750, "status": "ok", "ms": 18"#);
        for key in ITEM_FIELDS {
            let value = fields.get(*key).cloned().unwrap_or(Value::Null);
            text.push_str(&format!(", \"{key}\": {value}"));
        }
        text.push_str(", \"at_ms\": 1796816403000}");
        let item: CheckItem = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{kind}: {e}"));
        kinds.insert(
            serde_json::to_value(item.kind)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned(),
        );
        let back = serde_json::to_string(&item).unwrap();
        assert_eq!(
            serde_json::from_str::<Ordered>(&back).unwrap(),
            serde_json::from_str::<Ordered>(&text).unwrap(),
            "{kind}"
        );
        let page = checks_page(serde_json::from_str(&text).unwrap());
        assert_eq!(
            schema_errors("checks", &page),
            Vec::<String>::new(),
            "{kind}"
        );
    }
    // Every check type of census.md#checks has its item.
    let all: BTreeSet<String> = words_of::<CheckType>().into_iter().collect();
    assert_eq!(kinds, all);

    // A delay bucket of `delay_first`: before `created_at`, the same second, 2^(i-1) to 2^i, the largest.
    let bucket = |from: Value, to: Value, late: &str| json!({"from_s": from, "to_s": to, "late": late, "events": 3120});
    for (from, to, late) in [
        (Value::Null, json!(0), "no"),
        (json!(0), json!(1), "no"),
        (json!(1), json!(2), "no"),
        (json!(4096), json!(8192), "sync"),
        (json!(1_u64 << 62), json!(1_u64 << 63), "backdated"),
        (json!(2048), json!(4096), "unclassified"),
    ] {
        let b = bucket(from, to, late);
        let read: DelayBucket =
            serde_json::from_value(b.clone()).unwrap_or_else(|e| panic!("{b}: {e}"));
        assert_eq!(serde_json::to_value(&read).unwrap(), b);
    }
    for (from, to, late) in [
        (Value::Null, json!(1), "no"),
        (json!(0), json!(0), "no"),
        (json!(0), json!(2), "no"),
        (json!(1), json!(1), "no"),
        (json!(2), json!(3), "no"),
        (json!(3), json!(6), "no"),
        (json!(1_u64 << 63), json!(0), "sync"),
        (json!(4096), json!(8192), "late"),
    ] {
        let b = bucket(from, to, late);
        assert!(
            serde_json::from_value::<DelayBucket>(b.clone()).is_err(),
            "{b}"
        );
        let mut page: Value = serde_json::from_str(&golden("stats.delay")).unwrap();
        page["items"][0]["buckets"] = json!([b]);
        assert!(round_trip("stats.delay", &page.to_string()).is_err());
    }
}

/// A count as a float: every count of these tests is below 2^53, so the conversion is exact.
#[allow(clippy::as_conversions)]
fn float(n: u64) -> f64 {
    n as f64
}

/// A count of answers to id checks: mostly near the threshold of `min_answers`, sometimes up to 2^51.
fn answers() -> impl Strategy<Value = u64> {
    prop_oneof![3 => 0u64..40, 1 => 0u64..(1 << 51)]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    /// Property: the rate of each claim is its part of the classified answers (`served + not_served`) when there are
    /// at least `min_answers` of them, and at least one (0 / 0 is no rate), else `null`; `not_checkable` never enters
    /// a rate; the two claims keep two rates, which add up to 1 over the same counts; a document reads back with the
    /// same rates, and one more `min_answers` than its classified answers refuses a rate. Source of truth: the rule of
    /// docs/spec/statistics.md#id-checks, checked by multiplication (rate × classified = part), not by the division
    /// of the type.
    #[test]
    fn id_check_rates(
        served in answers(),
        not_served in answers(),
        not_checkable in any::<u64>(),
        other_not_checkable in any::<u64>(),
        min_answers in prop_oneof![0u64..45, Just(u64::MAX)],
    ) {
        let announced = AnnouncedAnswers::new(served, not_served, not_checkable, min_answers);
        let absent = ClaimedAbsentAnswers::new(served, not_served, not_checkable, min_answers);
        let classified = served + not_served;
        let rated = classified >= min_answers && classified > 0;
        prop_assert_eq!(announced.not_served_share.is_some(), rated);
        prop_assert_eq!(absent.served_share.is_some(), rated);
        if let (Some(a), Some(c)) = (announced.not_served_share, absent.served_share) {
            let d = float(classified);
            prop_assert!((a * d - float(not_served)).abs() <= d * f64::EPSILON, "{}", a);
            prop_assert!((c * d - float(served)).abs() <= d * f64::EPSILON, "{}", c);
            prop_assert!((a + c - 1.0).abs() <= 2.0 * f64::EPSILON, "{} + {}", a, c);
        }
        let counts = (announced.counts.served, announced.counts.not_served, announced.counts.not_checkable);
        prop_assert_eq!(counts, (served, not_served, not_checkable));
        prop_assert_eq!(absent.counts, announced.counts);
        // `not_checkable` is beside the rate, never in it.
        let other = AnnouncedAnswers::new(served, not_served, other_not_checkable, min_answers);
        prop_assert_eq!(other.not_served_share, announced.not_served_share);
        let other = ClaimedAbsentAnswers::new(served, not_served, other_not_checkable, min_answers);
        prop_assert_eq!(other.served_share, absent.served_share);

        let mut doc: Value = serde_json::from_str(&golden("stats.spot_checks")).unwrap();
        doc["params"]["min_answers"] = json!(min_answers);
        doc["items"] = json!([{ "relay": "wss://relay.example.com", "month": "2026-11",
            "announced": announced, "claimed_absent": absent }]);
        let back: Value = serde_json::from_str(&round_trip("stats.spot_checks", &doc.to_string()).unwrap()).unwrap();
        // `serde_json` reads a float of 16 or 17 digits up to one unit in the last place away from the printed one
        // (measured: 0.9999999999999891 read as 0.9999999999999892), so a rate reads back that near, and a `null`
        // as `null`.
        let near = |read: &Value, rate: Option<f64>| match (read.as_f64(), rate) {
            (Some(a), Some(b)) => (a - b).abs() <= 2.0 * f64::EPSILON * b,
            (None, None) => read.is_null(),
            _ => false,
        };
        prop_assert!(near(&back["items"][0]["announced"]["not_served_share"], announced.not_served_share));
        prop_assert!(near(&back["items"][0]["claimed_absent"]["served_share"], absent.served_share));
        if rated {
            doc["params"]["min_answers"] = json!(classified + 1);
            prop_assert!(round_trip("stats.spot_checks", &doc.to_string()).is_err());
        }
    }
}

/// Property: `SpreadBucket::from_b` gives the bucket of the column `b` of `arrival_spread`: `b` 0 is `[0, 1)` and `b`
/// i is `[2^(i-1), 2^i)`, so each bucket starts where the one before ends; every spread is in the bucket of the `b`
/// that the step gives it; a `b` of no bucket and bounds of no bucket are refused. Source of truth: the column
/// comment and the step of docs/spec/statistics.md#arrival-spread, `if(s = 0, 0, floor(log2(s)) + 1)` (here the bit
/// length of `s`), the 2^53 bound of api.md#conventions, and the three cases of #833.
#[test]
fn spread_bucket_bounds() {
    let bounds = |b: i8| SpreadBucket::from_b(b).map(|k| (k.from_ms, k.to_ms));
    assert_eq!(bounds(0), Some((0, 1)));
    assert_eq!(bounds(1), Some((1, 2)));
    assert_eq!(bounds(10), Some((512, 1024)));

    // The `b` of a spread by the step, and the horizon of 7 days, which ends in `b` 30.
    for s in [
        0u64,
        1,
        2,
        3,
        4,
        7,
        8,
        511,
        512,
        1023,
        1024,
        604_800_000,
        (1 << 52) - 1,
    ] {
        let b = if s == 0 {
            0
        } else {
            i8::try_from(u64::BITS - s.leading_zeros()).unwrap()
        };
        let (from, to) = bounds(b).unwrap();
        assert!(from <= s && s < to, "{s} in b {b}: [{from}, {to})");
    }
    assert_eq!(bounds(30), Some((1 << 29, 1 << 30)));

    // Every bucket reads back as it is written; the last ends at 2^52, the largest power of two below 2^53.
    let mut end = 0;
    for b in 0..=52 {
        let bucket = SpreadBucket::from_b(b).unwrap();
        assert_eq!(bucket.from_ms, end, "b {b}");
        end = bucket.to_ms;
        let text = serde_json::to_string(&bucket).unwrap();
        assert_eq!(
            text,
            format!(
                r#"{{"from_ms":{},"to_ms":{}}}"#,
                bucket.from_ms, bucket.to_ms
            )
        );
        assert_eq!(serde_json::from_str::<SpreadBucket>(&text).unwrap(), bucket);
    }
    assert_eq!(end, 1 << 52);
    for b in [i8::MIN, -1, 53, i8::MAX] {
        assert_eq!(bounds(b), None, "b {b}");
    }
    for (from, to) in [
        (0, 2),
        (1, 1),
        (1, 3),
        (2, 1),
        (3, 4),
        (512, 1023),
        (1_u64 << 52, 1_u64 << 53),
    ] {
        let err = serde_json::from_value::<SpreadBucket>(json!({ "from_ms": from, "to_ms": to }))
            .unwrap_err();
        assert!(
            err.to_string().contains("a bucket of the spread"),
            "[{from}, {to}): {err}"
        );
    }
}

/// The golden `name` with `edit`, read into its type and written back; the error of the type when it refuses it.
fn golden_with(name: &str, edit: impl FnOnce(&mut Value)) -> (Value, Result<Value, String>) {
    let mut doc: Value = serde_json::from_str(&golden(name)).unwrap();
    edit(&mut doc);
    let back = round_trip(name, &doc.to_string())
        .map(|text| serde_json::from_str(&text).unwrap())
        .map_err(|e| e.to_string());
    (doc, back)
}

/// A month not recorded of the rows `R` in the document `name`: the item names its month, holds each column of a
/// counted item of the golden as `null` with `not_recorded` in `missing`, in the order of the columns, and the
/// document with it reads, writes back the same and validates; a `0` or any value in place of a `null`, a column
/// left out, another word, or a column that `missing` leaves out is refused by the type and by the schema.
fn month_not_recorded<R: MonthRow>(name: &str) {
    let item = NotRecorded::<R>::new("2026-08".to_owned());
    let text = serde_json::to_string(&item).unwrap();
    let Ordered::Object(entries) = serde_json::from_str::<Ordered>(&text).unwrap() else {
        panic!("{name}: not an object")
    };
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    let mut want = vec!["month"];
    want.extend(R::COLUMNS);
    want.push("missing");
    assert_eq!(keys, want, "{name}");
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["month"], "2026-08");
    let words: serde_json::Map<String, Value> = R::COLUMNS
        .iter()
        .map(|c| ((*c).to_owned(), json!("not_recorded")))
        .collect();
    assert_eq!(value["missing"], Value::Object(words), "{name}");
    for column in R::COLUMNS {
        assert_eq!(value[*column], Value::Null, "{name}: {column}");
    }

    // The columns are those of a counted item: the month hides none and adds none.
    let doc: Value = serde_json::from_str(&golden(name)).unwrap();
    let counted = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| !i["month"].is_null() && !i[R::COLUMNS[0]].is_null())
        .unwrap();
    let mut columns: Vec<&str> = counted
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "month" && *k != "missing")
        .collect();
    let mut listed = R::COLUMNS.to_vec();
    columns.sort_unstable();
    listed.sort_unstable();
    assert_eq!(columns, listed, "{name}");

    let (doc, back) = golden_with(name, |d| {
        d["items"].as_array_mut().unwrap().insert(0, value.clone());
    });
    assert_eq!(back.unwrap(), doc, "{name}");
    assert_eq!(schema_errors(name, &doc), Vec::<String>::new(), "{name}");

    let mut bad: Vec<Value> = Vec::new();
    for column in R::COLUMNS {
        let mut zero = value.clone();
        zero[*column] = json!(0);
        bad.push(zero);
        let mut left_out = value.clone();
        left_out.as_object_mut().unwrap().remove(*column);
        bad.push(left_out);
        let mut unnamed = value.clone();
        unnamed["missing"].as_object_mut().unwrap().remove(*column);
        bad.push(unnamed);
        let mut other_word = value.clone();
        other_word["missing"][*column] = json!("not_measured");
        bad.push(other_word);
    }
    for item in bad {
        let (doc, back) = golden_with(name, |d| d["items"] = json!([item]));
        assert!(back.is_err(), "{name}: {}", doc["items"][0]);
        assert!(
            !schema_errors(name, &doc).is_empty(),
            "{name}: {}",
            doc["items"][0]
        );
    }
}

/// Property: in the v0.8 documents a value that is not known is `null` with its case, never `0` and never absent:
/// - a rate of an id check is `null` under `params.min_answers` classified answers, beside its counts, while a
///   measured rate of 0 stays `0.0` (docs/spec/statistics.md#id-checks: "a paged relay with only `known` samples has
///   no 'announced' rate, not a rate of 0");
/// - `stated_limit` is `null` when the relay states none of the limits of condition 5, and `null` with
///   `not_measured` in `missing` when the census does not run (docs/spec/api.md#res-stats, api.md#conventions);
///   `missing_share` is `null` when `expected` is 0;
/// - a month with no provenance is an item with its month and each other column `null`, named `not_recorded`
///   (docs/spec/statistics.md#rules, rule 7; docs/spec/config.md#provenance: "not_recorded", never "zero relays").
#[test]
fn v08_unknown_is_never_zero() {
    // The rates: one `null` and one `0.0` in the golden, both kept as they are.
    let (_, back) = golden_with("stats.spot_checks", |_| {});
    let back = back.unwrap();
    let quiet = back["items"][1].as_object().unwrap();
    assert_eq!(quiet["announced"]["not_served_share"], Value::Null);
    assert!(
        quiet["announced"]
            .as_object()
            .unwrap()
            .contains_key("not_served_share")
    );
    assert_eq!(quiet["claimed_absent"]["served_share"], json!(0.0));
    // 20 classified answers have a rate under `min_answers` 20 and none under 21; with 21 a rate is refused, and so
    // is a `0` or a `null` that hides the rate of 20 answers.
    let twenty = |min: u64| {
        json!({ "relay": "wss://relay.example.org", "month": "2026-11",
            "announced": AnnouncedAnswers::new(15, 5, 9, min),
            "claimed_absent": ClaimedAbsentAnswers::new(15, 5, 9, min) })
    };
    assert_eq!(twenty(20)["announced"]["not_served_share"], json!(0.25));
    assert_eq!(twenty(20)["claimed_absent"]["served_share"], json!(0.75));
    assert_eq!(twenty(21)["announced"]["not_served_share"], Value::Null);
    for (min, item, fits) in [
        (20, twenty(20), true),
        (21, twenty(21), true),
        (21, twenty(20), false),
        (20, twenty(21), false),
    ] {
        let (doc, back) = golden_with("stats.spot_checks", |d| {
            d["params"]["min_answers"] = json!(min);
            d["items"] = json!([item]);
        });
        assert_eq!(back.is_ok(), fits, "min_answers {min}: {}", doc["items"]);
        assert_eq!(
            schema_errors("stats.spot_checks", &doc),
            Vec::<String>::new()
        );
    }
    let (_, back) = golden_with("stats.spot_checks", |d| {
        d["items"][0]["announced"]["not_served_share"] = json!(0);
    });
    assert!(back.is_err());

    // `stated_limit`: none stated, or not measured with its word; a limit object with no limit is refused.
    let (doc, back) = golden_with("stats.selective_absence", |_| {});
    let back = back.unwrap();
    assert_eq!(back, doc);
    assert_eq!(back["items"][1]["stated_limit"], Value::Null);
    assert_eq!(back["items"][1]["missing"], json!({}));
    assert_eq!(back["items"][2]["missing_share"], Value::Null);
    assert_eq!(back["items"][2]["expected"], json!(0));
    let (doc, back) = golden_with("stats.selective_absence", |d| {
        d["items"][1]["missing"] = json!({ "stated_limit": "not_measured" });
    });
    let back = back.unwrap();
    assert_eq!(back, doc);
    assert_eq!(back["items"][1]["stated_limit"], Value::Null);
    assert_eq!(back["items"][1]["missing"]["stated_limit"], "not_measured");
    assert_eq!(
        schema_errors("stats.selective_absence", &doc),
        Vec::<String>::new()
    );
    let (_, back) = golden_with("stats.selective_absence", |d| {
        d["items"][0]["missing"]["stated_limit"] = json!("not_measured");
    });
    assert!(back.is_err(), "a stated limit is measured");

    // With none of the expected events audited `removed` is null with its word, never 0, and the share stays while some
    // were refused; with nothing refused either, the share is null too; with nothing expected both are known.
    let item = |refused: u64, share: Value, removed: Value, missing: Value| {
        golden_with("stats.selective_absence", |d| {
            let item = &mut d["items"][0];
            item["refused_or_never"] = json!(refused);
            item["missing_share"] = share.clone();
            item["removed"] = removed.clone();
            item["missing"] = missing.clone();
        })
    };
    let removed = json!({ "removed": "not_audited" });
    let both = json!({ "removed": "not_audited", "missing_share": "not_audited" });
    for (refused, share, word) in [(640, json!(0.8), &removed), (0, Value::Null, &both)] {
        let (doc, back) = item(refused, share, Value::Null, word.clone());
        assert_eq!(back.unwrap(), doc);
        assert_eq!(
            schema_errors("stats.selective_absence", &doc),
            Vec::<String>::new()
        );
    }
    for (refused, share, removed, missing) in [
        (640, json!(0.8), json!(0), json!({})),
        (640, json!(0.8), Value::Null, json!({})),
        (640, Value::Null, Value::Null, both.clone()),
        (0, json!(0), Value::Null, removed),
        (
            0,
            Value::Null,
            Value::Null,
            json!({ "removed": "not_audited" }),
        ),
    ] {
        let (doc, back) = item(refused, share, removed, missing);
        assert!(back.is_err(), "{doc}");
    }
    for (limit, stated) in [
        (json!([false, false, 0]), false),
        (json!([true, false, 0]), true),
        (json!([false, true, 0]), true),
        (json!([false, false, 1]), true),
    ] {
        let fields = json!({ "payment_required": limit[0], "restricted_writes": limit[1],
            "min_pow_difficulty": limit[2] });
        assert_eq!(
            serde_json::from_value::<StatedLimit>(fields.clone()).is_ok(),
            stated,
            "{fields}"
        );
    }

    // `still_served`: null with its word, and neither alone; a 0 that was measured stays a 0.
    let (_, back) = golden_with("stats.deletion_compliance", |_| {});
    let back = back.unwrap();
    assert_eq!(back["items"][1]["still_served"], json!(0));
    assert_eq!(back["items"][2]["still_served"], Value::Null);
    assert_eq!(back["items"][2]["missing"]["still_served"], "not_measured");
    for (path, value) in [
        ("/items/2/still_served", json!(0)),
        ("/items/2/missing", json!({})),
        ("/items/1/still_served", Value::Null),
    ] {
        let (_, back) = golden_with("stats.deletion_compliance", |d| {
            *d.pointer_mut(path).unwrap() = value.clone();
        });
        assert!(back.is_err(), "{path} = {value}");
    }

    // A month with no provenance, in each document whose table reads `sightings`.
    month_not_recorded::<ArrivalSpread>("stats.arrival_spread");
    month_not_recorded::<DeletionCompliance>("stats.deletion_compliance");
    month_not_recorded::<NoHolderLeft>("stats.no_holder_left");
    month_not_recorded::<SelectiveAbsence>("stats.selective_absence");
    month_not_recorded::<OneGroup>("stats.one_group");
}

/// Property: the rows of the v0.8 documents are built and read only when their numbers fit together, so a read
/// never prints a share or a class that its counts deny, and a value of a closed list (the band of k, `meaning`,
/// `explanations`) reads only as written. Each class of a table is a `countIf` of its own case, so the classes are
/// apart. Source of truth: the tables and classes of docs/spec/statistics.md#v08 and its sections; the golden
/// documents are rows that fit.
#[test]
fn v08_rows_fit_together() {
    let reversed: Vec<Value> = serde_json::from_str::<Value>(&golden("stats.selective_absence"))
        .unwrap()["explanations"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .cloned()
        .collect();
    for (name, path, value) in [
        // A p50 after the p95, a band of k that the step never writes, a band with no event.
        (
            "stats.arrival_spread",
            "/items/1/p50_ms",
            json!({ "from_ms": 8192, "to_ms": 16384 }),
        ),
        ("stats.arrival_spread", "/items/1/k_band", json!(4)),
        ("stats.arrival_spread", "/items/1/events", json!(0)),
        // A histogram with one event more than the band, or in another order.
        (
            "stats.arrival_spread",
            "/items/1/buckets/0/events",
            json!(700_001),
        ),
        ("stats.arrival_spread", "/items/1/buckets", json!([])),
        // Classes that do not add up to `told`, above it, below it and past u64.
        ("stats.deletion_compliance", "/items/0/unknown", json!(158)),
        ("stats.deletion_compliance", "/items/0/told", json!(4119)),
        (
            "stats.deletion_compliance",
            "/items/0/unknown",
            json!(u64::MAX),
        ),
        // More events in the three sets than `events`.
        (
            "stats.no_holder_left",
            "/items/3/none_left",
            json!(5_418_127),
        ),
        ("stats.no_holder_left", "/items/3/caused", json!(u64::MAX)),
        // A word for a column that has its number.
        (
            "stats.no_holder_left",
            "/items/3/missing",
            json!({ "caused": "not_measured" }),
        ),
        (
            "stats.arrival_spread",
            "/items/1/missing",
            json!({ "events": "not_recorded" }),
        ),
        // Missing events past `expected`, `removed` past `audited`, `audited` past `expected`, a share that the counts
        // do not give.
        (
            "stats.selective_absence",
            "/items/1/refused_or_never",
            json!(49_951),
        ),
        ("stats.selective_absence", "/items/1/removed", json!(40_001)),
        ("stats.selective_absence", "/items/1/audited", json!(50_001)),
        (
            "stats.selective_absence",
            "/items/1/missing_share",
            json!(0.0251),
        ),
        (
            "stats.selective_absence",
            "/items/1/missing_share",
            Value::Null,
        ),
        (
            "stats.selective_absence",
            "/items/2/missing_share",
            json!(0.0),
        ),
        (
            "stats.selective_absence",
            "/items/1/missing",
            json!({ "stated_limit": "not_recorded" }),
        ),
        (
            "stats.selective_absence",
            "/items/1/missing",
            json!({ "expected": "not_measured" }),
        ),
        ("stats.selective_absence", "/authors/0/days", json!(0)),
        ("stats.selective_absence", "/authors/0/days", json!(41)),
        (
            "stats.selective_absence",
            "/authors/0/missing_share",
            json!(0.9),
        ),
        ("stats.selective_absence", "/authors/0/removed", json!(3)),
        ("stats.selective_absence", "/explanations", json!(reversed)),
        (
            "stats.selective_absence",
            "/explanations",
            json!(reversed[1..]),
        ),
        // A rate that its counts do not give, one with `not_checkable` counted as not served, a `null` rate over
        // `min_answers`, a rate under it.
        (
            "stats.spot_checks",
            "/items/0/announced/not_served_share",
            json!(0.05),
        ),
        (
            "stats.spot_checks",
            "/items/0/announced/not_served_share",
            json!(60.0 / 1212.0),
        ),
        (
            "stats.spot_checks",
            "/items/0/claimed_absent/served_share",
            Value::Null,
        ),
        (
            "stats.spot_checks",
            "/items/1/announced/not_served_share",
            json!(0.2),
        ),
        ("stats.spot_checks", "/params/min_answers", json!(1201)),
    ] {
        let (_, back) = golden_with(name, |d| *d.pointer_mut(path).unwrap() = value.clone());
        assert!(back.is_err(), "{name}{path} = {value}");
    }
    for name in [
        "stats.arrival_spread",
        "stats.spot_checks",
        "stats.deletion_compliance",
        "stats.no_holder_left",
        "stats.selective_absence",
        "stats.relay_reach",
        "stats.relay_census",
        "stats.one_group",
        "stats.zaps",
    ] {
        let (_, back) = golden_with(name, |d| {
            d["meaning"] = json!("the relays that lose events");
        });
        assert!(back.is_err(), "{name}: another meaning");
    }

    // A row twice, a cell twice, a month not recorded beside a row of its month or twice: each is refused; the same
    // row in a month of its own reads.
    let month_rows = [
        "stats.arrival_spread",
        "stats.deletion_compliance",
        "stats.no_holder_left",
        "stats.selective_absence",
    ];
    for name in month_rows.iter().chain(&["stats.spot_checks"]) {
        let (_, back) = golden_with(name, |d| {
            let items = d["items"].as_array_mut().unwrap();
            items.push(items.last().unwrap().clone());
        });
        assert!(back.is_err(), "{name}: a row twice");
        let (_, back) = golden_with(name, |d| {
            let items = d["items"].as_array_mut().unwrap();
            let mut other = items.last().unwrap().clone();
            other["month"] = json!("2026-12");
            items.push(other);
        });
        assert!(back.is_ok(), "{name}: the row in a month of its own");
    }
    let (_, back) = golden_with("stats.selective_absence", |d| {
        let cells = d["authors"].as_array_mut().unwrap();
        cells.push(cells[0].clone());
    });
    assert!(back.is_err(), "a cell twice");
    for name in month_rows {
        // The month of the last row, not recorded: it reads in a month of its own, never beside that row.
        for (month, apart) in [("2026-07", true), ("", false)] {
            let (_, back) = golden_with(name, |d| {
                let items = d["items"].as_array_mut().unwrap();
                let mut item = items.last().unwrap().clone();
                let row = item.as_object_mut().unwrap();
                let words: serde_json::Map<String, Value> = row
                    .keys()
                    .filter(|k| *k != "month" && *k != "missing")
                    .map(|k| (k.clone(), json!("not_recorded")))
                    .collect();
                for (key, value) in row.iter_mut() {
                    if key != "month" {
                        *value = Value::Null;
                    } else if !month.is_empty() {
                        *value = json!(month);
                    }
                }
                row.insert("missing".to_owned(), Value::Object(words));
                items.push(item);
            });
            assert_eq!(
                back.is_ok(),
                apart,
                "{name}: a month not recorded {month:?}"
            );
        }
    }
    for name in ["stats.arrival_spread", "stats.no_holder_left"] {
        let (_, back) = golden_with(name, |d| {
            let items = d["items"].as_array_mut().unwrap();
            items.push(items[0].clone());
        });
        assert!(back.is_err(), "{name}: a month not recorded twice");
    }

    // The type of a row names the row and the rule it breaks.
    let row = |name: &str, path: &str| -> Value {
        serde_json::from_str::<Value>(&golden(name))
            .unwrap()
            .pointer(path)
            .unwrap()
            .clone()
    };
    let mut spread = row("stats.arrival_spread", "/items/1");
    spread["max_ms"] = json!({ "from_ms": 1024, "to_ms": 2048 });
    let mut compliance = row("stats.deletion_compliance", "/items/0");
    compliance["removed"] = json!(3651);
    let mut holders = row("stats.no_holder_left", "/items/1");
    holders["not_audited"] = json!(8_810_204);
    let mut absence = row("stats.selective_absence", "/items/1");
    absence["audited"] = json!(49);
    let mut cell = row("stats.selective_absence", "/authors/0");
    cell["days"] = json!(0);
    for (err, words) in [
        (
            serde_json::from_value::<ArrivalSpread>(spread).unwrap_err(),
            "2026-11 kind 1 k_band 2: events, p50_ms, p95_ms and max_ms are those of the buckets",
        ),
        (
            serde_json::from_value::<DeletionCompliance>(compliance).unwrap_err(),
            "2026-11 wss://relay.example.com kind 1: still_served + still_announced + removed + unknown = told",
        ),
        (
            serde_json::from_value::<NoHolderLeft>(holders).unwrap_err(),
            "2026-10 kind 1: none_left + caused + not_audited is at most events",
        ),
        (
            serde_json::from_value::<SelectiveAbsence>(absence).unwrap_err(),
            "2026-11 wss://relay.example.com kind 1: removed is at most audited",
        ),
        (
            serde_json::from_value::<AuthorCell>(cell).unwrap_err(),
            "days is at least 1 and at most expected",
        ),
    ] {
        assert!(err.to_string().contains(words), "{err}");
    }

    // The band of k: the six values of the column `kb`, by their lower bound, and no other byte.
    for kb in 0..=u8::MAX {
        let band = KBand::try_from(kb);
        assert_eq!(band.is_ok(), [2, 3, 5, 10, 20, 50].contains(&kb), "{kb}");
        if let Ok(band) = band {
            assert_eq!(u8::from(band), kb);
        }
    }
}

/// The text of a section of the specification with its links left out: ` ([text](target))` and `[text](target)`
/// become nothing and `text`.
fn without_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let Some(mid) = rest[open..].find("](").map(|m| open + m) else {
            break;
        };
        let Some(close) = rest[mid..].find(')').map(|c| mid + c) else {
            break;
        };
        let label = &rest[open + 1..mid];
        if open >= 2 && &rest[open - 2..open] == " (" && rest[close + 1..].starts_with(')') {
            // ` ([text](target))`: a reference, left out with its brackets.
            out.push_str(&rest[..open - 2]);
            rest = &rest[close + 2..];
        } else {
            out.push_str(&rest[..open]);
            out.push_str(label);
            rest = &rest[close + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// Property: `meaning` of each v0.8 document is a sentence of the section of its table, `explanations` are the other
/// explanations of the section of selective absence in its order, and no v0.8 document or its schema holds a word
/// that its numbers do not claim. Source of truth: the text of docs/spec/statistics.md (links left out) and the list of
/// words of `stats_words_v08` in docs/spec/statistics.md#v08.
#[test]
fn v08_words_of_their_sections() {
    for (name, anchor) in [
        ("stats.arrival_spread", "arrival-spread"),
        ("stats.spot_checks", "id-checks"),
        ("stats.deletion_compliance", "deletion-compliance"),
        ("stats.no_holder_left", "no-holder-left"),
        ("stats.selective_absence", "selective-absence"),
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let meaning = doc["meaning"].as_str().unwrap();
        let text = without_links(&section("statistics.md", anchor));
        assert!(text.contains(meaning), "{name}: {meaning}");
        let words = section("statistics.md", "v08");
        // The document and its schema, which `bigbrotr schema json` prints.
        let schema = DOCUMENTS.iter().find(|d| d.name == name).unwrap().schema;
        let printed = format!("{}{}", golden(name), (schema)().to_value()).to_lowercase();
        for word in [
            "propagation",
            "censorship",
            "evidence",
            "lost from Nostr",
            "availability",
        ] {
            assert!(words.contains(&format!("\"{word}\"")), "{word}");
            assert!(!printed.contains(&word.to_lowercase()), "{name}: {word}");
        }
    }
    let doc: Value = serde_json::from_str(&golden("stats.selective_absence")).unwrap();
    let [a, b, c] = [0, 1, 2].map(|i| doc["explanations"][i].as_str().unwrap());
    let text = section("statistics.md", "selective-absence");
    assert!(
        text.contains(&format!("cannot show censorship: {a}, {b}, and {c}.")),
        "{a} | {b} | {c}"
    );
}

/// Property: `core` has one list of the sentences: each statistics document, and no other question, is in it once, with
/// the `meaning` that the document prints; the sentences of the questions of the first sets are those of the
/// specification. A document with another sentence is refused. Source of truth: the names of the documents, and the table
/// of docs/spec/statistics.md#reads ("The sentence of each document").
#[test]
fn meanings_are_one_list() {
    let documents: BTreeSet<&str> = DOCUMENTS
        .iter()
        .filter_map(|d| d.name.strip_prefix("stats."))
        // the numbers of the list over time are no question
        .filter(|name| *name != "summary")
        .collect();
    let listed: BTreeSet<&str> = QUESTIONS.iter().map(|question| question.name).collect();
    assert_eq!(listed, documents);
    assert_eq!(QUESTIONS.len(), documents.len());
    let specified: BTreeMap<String, String> = section("statistics.md", "reads")
        .lines()
        .filter_map(|l| l.strip_prefix("| `stats."))
        .map(|row| {
            let (question, sentence) = row.split_once("` | ").unwrap();
            let sentence = sentence.strip_suffix(" |").unwrap().replace('`', "");
            (question.to_owned(), sentence)
        })
        .collect();
    assert_eq!(specified.len(), 9, "{specified:?}");
    for question in QUESTIONS {
        let (sentence, name) = (question.meaning, format!("stats.{}", question.name));
        let doc: Value = serde_json::from_str(&golden(&name)).unwrap();
        assert_eq!(doc["meaning"], sentence, "{name}");
        if let Some(specified) = specified.get(question.name) {
            assert_eq!(specified, sentence, "{name}");
        }
        let mut other = doc.clone();
        other["meaning"] = json!("Events.");
        assert!(round_trip(&name, &other.to_string()).is_err(), "{name}");
    }
}

mod stats {
    use super::*;

    /// Property: the `meaning` of each statistics document that counts events says "published" or "standing", one of
    /// the two, and that of a document that counts no events says neither. Source of truth: the table of
    /// docs/spec/api.md#published-standing, whose first row is every question that no other row names.
    #[test]
    fn meaning_names_published_or_standing() {
        let text = section("api.md", "published-standing");
        let named = |word: &str| -> BTreeSet<&str> {
            let row = text.lines().find(|l| l.starts_with(&format!("| {word} |")));
            let names = row.unwrap().split('`').skip(1).step_by(2);
            names.filter_map(|n| n.strip_prefix("stats.")).collect()
        };
        let (standing, none) = (named("standing"), named("no events"));
        assert!(!standing.is_empty() && !none.is_empty());
        for question in QUESTIONS {
            let want = match question.name {
                name if standing.contains(name) => (Counted::Standing, vec!["standing"]),
                name if none.contains(name) => (Counted::NoEvents, vec![]),
                _ => (Counted::Published, vec!["published"]),
            };
            let doc: Value =
                serde_json::from_str(&golden(&format!("stats.{}", question.name))).unwrap();
            let meaning = doc["meaning"].as_str().unwrap().to_lowercase();
            let words = meaning.split(|c: char| !c.is_alphanumeric());
            let said: Vec<&str> = words
                .filter(|w| ["published", "standing"].contains(w))
                .collect();
            assert_eq!(
                (question.counted, said),
                want,
                "{}: {meaning}",
                question.name
            );
        }
    }

    /// Property: a question has the group under which the statistics index shows it, and the questions stand in its order.
    /// Source of truth: the table of docs/spec/web.md#stats-index, which names the page of a question in the row of its group.
    #[test]
    fn themes_of_the_index() {
        let text = section("web.md", "stats-index");
        let rows = text.lines().filter(|l| l.starts_with("| ")).skip(1);
        let rows: Vec<(&str, &str)> = rows
            .map(|row| (row.split('`').nth(1).unwrap(), row))
            .collect();
        assert_eq!(rows.len(), 5, "{rows:?}");
        for (token, _) in &rows {
            assert!(
                serde_json::from_value::<Theme>(json!(token)).is_ok(),
                "{token}"
            );
        }
        let (mut found, mut last) = (0, 0);
        for question in QUESTIONS {
            let page = format!("`/stats/{}`", question.name.replace('_', "-"));
            let theme = json!(question.theme);
            for (token, _) in rows.iter().filter(|(_, row)| row.contains(&page)) {
                assert_eq!(theme, *token, "{page}");
                let at = text.find(&page).unwrap();
                assert!(at > last, "{page}");
                last = at;
                found += 1;
            }
        }
        assert!(found >= 8, "{found} pages of the table have a document");
    }
}

/// Property: the item of `delay` has the total of its histogram, and the buckets that hold the nearest-rank median and
/// 95th percentile; a bucket is `-1` before `created_at`, 0 the same second, i from 2^(i-1) to 2^i seconds, and any
/// other value of the column is no item; with no live arrival there is no percentile. Source of truth: the numbers by
/// hand, and the golden document, whose numbers were computed from its buckets with Python.
#[test]
fn delay_numbers_from_the_histogram() {
    let of = |histogram: &[(i8, Late, u64)]| {
        let histogram = histogram.iter().map(|(b, late, n)| ((*b, *late), *n));
        Delay::of("2026-11".to_owned(), 1, 100, &histogram.collect())
    };
    let bounds = |b: Option<DelayBounds>| b.map(|b| (b.from_s(), b.to_s()));
    let numbers = |histogram: &[(i8, Late, u64)]| {
        let d = of(histogram).unwrap();
        (d.events, d.events_live, bounds(d.p50_s), bounds(d.p95_s))
    };
    // 20 arrivals: rank 10 is the last of the second bucket, rank 19 the last but one of all.
    let twenty = [
        (-1, Late::No, 4),
        (0, Late::No, 6),
        (3, Late::No, 8),
        (13, Late::Sync, 2),
    ];
    let want = (100, 20, Some((Some(0), 1)), Some((Some(4096), 8192)));
    assert_eq!(numbers(&twenty), want);
    let early = (100, 3, Some((None, 0)), Some((None, 0)));
    assert_eq!(numbers(&[(-1, Late::No, 3), (2, Late::No, 0)]), early);
    assert_eq!(numbers(&[]), (100, 0, None, None));
    assert_eq!(of(&[(2, Late::No, 0)]).unwrap().buckets, []);
    assert_eq!(bounds(DelayBounds::of(63)), Some((Some(1 << 62), 1 << 63)));
    for b in [-2, 64, i8::MIN, i8::MAX] {
        assert_eq!(DelayBounds::of(b), None, "{b}");
        assert_eq!(of(&[(b, Late::No, 1)]), None, "{b}");
    }

    let doc: StatsDelayDoc = serde_json::from_str(&golden("stats.delay")).unwrap();
    let item = &doc.items.unwrap()[0];
    let b = |bounds: DelayBounds| match bounds.from_s() {
        None => -1,
        Some(0) => 0,
        Some(_) => i8::try_from(bounds.to_s().trailing_zeros()).unwrap(),
    };
    let histogram = item
        .buckets
        .iter()
        .map(|x| ((b(x.bounds), x.late), x.events));
    let again = Delay::of(
        item.month.clone(),
        item.kind,
        item.events,
        &histogram.collect(),
    );
    assert_eq!(again.as_ref(), Some(item));
}

/// Property: `bigbrotr.kinds/1` has every line of the registry in the order of its first kind, a range cut where its
/// level, its class or a line of its own changes; a kind asked by number has its item also when no line names it. The
/// level is that of the policy. Source of truth: the file config/kinds.tsv, read here, and the levels set by hand.
#[test]
fn kinds_are_the_registry() {
    let file = include_str!("../../../config/kinds.tsv");
    let lines: Vec<Vec<&str>> = file
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split('\t').collect())
        .collect();
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    let items = kinds_of_registry(&[], &policy);
    let bounds = |i: &KindItem| match (i.kind_min, i.kind_max) {
        (a, b) if a == b => a.to_string(),
        (a, b) => format!("{a}-{b}"),
    };
    let first = |text: &str| text.split('-').next().unwrap().parse::<u16>().unwrap();
    let mut want: Vec<(u16, String, String)> = lines
        .iter()
        .map(|l| (first(l[0]), l[1].to_owned(), l[3].to_owned()))
        .collect();
    // stable: two lines with one first kind stay in the order of the file
    want.sort_by_key(|line| line.0);
    let found: Vec<(u16, String, String)> = items
        .iter()
        .map(|i| {
            (
                i.kind_min,
                i.name.clone().unwrap(),
                i.family.as_str().to_owned(),
            )
        })
        .collect();
    assert_eq!(found, want);
    assert!(items.iter().any(|i| bounds(i) == "6000-6999"), "{items:?}");

    let relay = kinds_of_registry(&[Family::Relay], &policy);
    let of_relay = lines.iter().filter(|l| l[3] == "relay").count();
    assert_eq!(relay.len(), of_relay);

    // 6969 has a line of its own, in another family, so its level says nothing of the range
    let level = |kind: u16, level| (Selector::Kind(Kind(kind)), level);
    let of_two = [level(6500, Level::Skip), level(6969, Level::Skip)];
    let policy = KindPolicy::new(&of_two, Level::Full).unwrap();
    let cut: Vec<(String, Level)> = kinds_of_registry(&[Family::Machine], &policy)
        .iter()
        .filter(|i| (6000..=6999).contains(&i.kind_min))
        .map(|i| (bounds(i), i.level))
        .collect();
    let full = |text: &str| (text.to_owned(), Level::Full);
    let skip = |text: &str| (text.to_owned(), Level::Skip);
    let want = [full("6000-6499"), skip("6500"), full("6501-6999")];
    assert_eq!(cut, want);

    let two = kinds_named(&[1, 65_000], &policy);
    let unknown = KindItem {
        kind_min: 65_000,
        kind_max: 65_000,
        name: None,
        nip: None,
        family: Family::Other,
        class: None,
        level: Level::Full,
        marks: vec![],
    };
    assert_eq!((two.len(), &two[1]), (2, &unknown));
    // the example of api.md#res-kinds, whose kind 1059 is stored without its content
    let lean = KindPolicy::new(&[level(1059, Level::Lean)], Level::Full).unwrap();
    let doc: KindsDoc = serde_json::from_str(&golden("kinds")).unwrap();
    assert_eq!(kinds_named(&[1, 1059, 30_023], &lean), doc.items);
}

/// Property: the item of a month and kind has the numbers of the histogram that it prints: the total, the mean, the
/// nearest-rank median and 90th percentile, the events on one relay and their share; a bucket with no event is not
/// printed, and a histogram with no event is no item. Source of truth: the numbers by hand, and the golden document,
/// whose numbers were computed from its buckets with Python.
#[test]
fn replication_numbers_from_the_histogram() {
    let of =
        |histogram: &[(u32, u64)]| ReplicationNumbers::of(&histogram.iter().copied().collect());
    let numbers = |histogram: &[(u32, u64)]| {
        let r = of(histogram).unwrap();
        (
            r.events,
            r.relays_mean,
            (r.relays_p50, r.relays_p90),
            (r.one_relay, r.one_relay_share),
        )
    };
    // Four events on 1, 1, 2 and 7 relays: rank 2 of 4 is the second one, rank 3.6 rounds up to the fourth.
    assert_eq!(
        numbers(&[(1, 2), (2, 1), (7, 1)]),
        (4, 2.75, (1, 7), (2, 0.5))
    );
    // Ten events: rank 5 and rank 9, the last ones of their buckets.
    assert_eq!(
        numbers(&[(2, 5), (3, 4), (9, 1)]),
        (10, 3.1, (2, 3), (0, 0.0))
    );
    assert_eq!(numbers(&[(1, 1)]), (1, 1.0, (1, 1), (1, 1.0)));
    let gap = of(&[(1, 0), (2, 3), (4, 0)]).unwrap();
    assert_eq!(gap.buckets.len(), 1);
    assert_eq!((gap.one_relay, gap.relays_p90), (0, 2));
    assert_eq!(of(&[]), None);
    assert_eq!(of(&[(1, 0)]), None);

    let doc: ReplicationDoc = serde_json::from_str(&golden("stats.replication")).unwrap();
    let item = &doc.items.unwrap()[0].numbers;
    let histogram = item
        .buckets
        .iter()
        .map(|b| (b.relays_max, b.events))
        .collect();
    assert_eq!(ReplicationNumbers::of(&histogram).as_ref(), Some(item));
}

/// Property: the statistics documents have the keys of the one sentence of api.md#res-stats, in its order: every key
/// that the sentence leaves to no question is in each document, and the fields of the questions, `coverage` and
/// `kept` are in the documents that the section names; also the keys of `stated_limit` and of a cell of `authors`.
/// Source of truth: the text of api.md#res-stats.
#[test]
fn v08_keys_of_api_md() {
    let text = section("api.md", "res-stats");
    let quoted = |line: &str| -> Vec<String> {
        line.split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    };
    let start = "**The keys of every statistics document**, in this order: ";
    let order = between(&text, start, " (from v0.6). The fields of a question");
    let (before, after) = order.split_once("the fields of the question").unwrap();
    let (before, after) = (quoted(before), quoted(after));
    let limit = between(&text, "`stated_limit` is `", "`");
    let cell = quoted(between(&text, "A cell of `authors` has ", ".\n"));
    let own = between(
        &text,
        "The fields of a question are its own keys beside `items`: ",
        ". `coverage`",
    );
    let kept = quoted(between(
        &text,
        "`kept` is on the questions that read a table of the monthly job (",
        ")",
    ));
    assert_eq!(kept.len(), 8, "{kept:?}");
    for doc in DOCUMENTS.iter().filter(|d| d.name.starts_with("stats.")) {
        let word = doc.name["stats.".len()..].replace('_', "-");
        let keys = keys_in_order(&golden(doc.name));
        let has_range = !NO_RANGE.contains(&&doc.name["stats.".len()..]);
        let before = before.iter().filter(|k| has_range || *k != "range");
        let before: Vec<String> = before.cloned().collect();
        let fields: Vec<String> = keys[before.len()..]
            .iter()
            .take_while(|k| !after.contains(k))
            .cloned()
            .collect();
        let want: Vec<String> = before
            .iter()
            .chain(&fields)
            .chain(after.iter().filter(|k| match k.as_str() {
                "kept" => kept.contains(&word),
                "coverage" | "skipped_kinds" | "left_out_kinds" => keys.contains(k),
                // One object, no page.
                "items" | "next" => word != "relay",
                _ => true,
            }))
            .cloned()
            .collect();
        assert_eq!(keys, want, "{}", doc.name);
        // `stats relay` has the parts of its example and `deletions` the two of its row; the sentence has the rest.
        if !["relay", "deletions"].contains(&word.as_str()) {
            for field in fields {
                assert!(own.contains(&format!("`{field}`")), "{word}: {field}");
            }
        }
    }
    let doc: Value = serde_json::from_str(&golden("stats.selective_absence")).unwrap();
    let stated = doc["items"][0]["stated_limit"].as_object().unwrap();
    let mut written: Vec<&str> = stated.keys().map(String::as_str).collect();
    let mut listed: Vec<&str> = limit
        .trim_matches(['{', '}'])
        .split(", ")
        .map(|k| k.trim_matches('"'))
        .collect();
    written.sort_unstable();
    listed.sort_unstable();
    assert_eq!(written, listed);
    let Ordered::Object(entries) =
        serde_json::from_str::<Ordered>(&golden("stats.selective_absence")).unwrap()
    else {
        panic!("not an object")
    };
    let authors = entries.into_iter().find(|(k, _)| k == "authors").unwrap().1;
    let Ordered::Array(cells) = authors else {
        panic!("authors is a list")
    };
    let Some(Ordered::Object(first)) = cells.into_iter().next() else {
        panic!("a cell")
    };
    let keys: Vec<String> = first.into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, cell);
}

/// The keys of the object of `text`, in their order.
fn keys_in_order(text: &str) -> Vec<String> {
    let Ordered::Object(entries) = serde_json::from_str::<Ordered>(text).unwrap() else {
        panic!("not an object: {text}")
    };
    entries.into_iter().map(|(k, _)| k).collect()
}

/// A v0.8 page with `[]` under each of `keys`: it reads with each key kept, prints again to the same bytes, in the
/// key order of its golden and with `"<key>": []`, and it is valid under its schema. The key left out, or `null` in
/// place of the list, is refused by the type and by the schema: a page with no row still has its list.
fn empty_page(name: &str, keys: &[&str]) {
    let (doc, back) = golden_with(name, |d| {
        for key in keys {
            d[*key] = json!([]);
        }
    });
    assert_eq!(back, Ok(doc.clone()), "{name}: {keys:?}");
    let pretty = printed(name, &doc.to_string(), true).unwrap();
    assert_eq!(
        printed(name, &pretty, true).unwrap(),
        pretty,
        "{name}: printed again"
    );
    assert_eq!(
        keys_in_order(&pretty),
        keys_in_order(&golden(name)),
        "{name}"
    );
    for key in keys {
        assert!(
            pretty.contains(&format!("\n  \"{key}\": [],\n")),
            "{name}: {pretty}"
        );
    }
    assert_eq!(schema_errors(name, &doc), Vec::<String>::new(), "{name}");

    for key in keys {
        let mut left_out = doc.clone();
        left_out.as_object_mut().unwrap().remove(*key);
        assert!(!schema_errors(name, &left_out).is_empty(), "{name}: {key}");
        // a list that is not known is null: a page of its own, never the empty one
        let mut null = doc.clone();
        null[*key] = Value::Null;
        let read = round_trip(name, &null.to_string()).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&read).unwrap(), null);
        assert_eq!(schema_errors(name, &null), Vec::<String>::new(), "{name}");
    }
}

/// A page whose one item is a month not recorded reads back with that item, and the empty page of `name` with none:
/// the two stay apart, neither turns into the other.
fn only_a_month_not_recorded<R: MonthRow>(name: &str) {
    let item = serde_json::to_value(NotRecorded::<R>::new("2026-11".to_owned())).unwrap();
    let (doc, back) = golden_with(name, |d| {
        d["items"] = json!([item]);
        if d.get("authors").is_some() {
            d["authors"] = json!([]);
        }
    });
    assert_eq!(back, Ok(doc.clone()), "{name}");
    assert_eq!(doc["items"].as_array().unwrap().len(), 1, "{name}");
    assert_eq!(schema_errors(name, &doc), Vec::<String>::new(), "{name}");
    let (empty, _) = golden_with(name, |d| d["items"] = json!([]));
    let empty = round_trip(name, &empty.to_string()).unwrap();
    let one = round_trip(name, &doc.to_string()).unwrap();
    assert_ne!(empty, one, "{name}");
}

/// Property: a filter of recorded months with no row of arrival spread answers `"items": []`, a page that reads,
/// prints again to the same bytes and validates, and is not the page of a month not recorded. Source of truth:
/// api.md#pagination (`items` is a list, of any length) and rule 7 of statistics.md#rules.
#[test]
fn arrival_spread_empty_page() {
    empty_page("stats.arrival_spread", &["items"]);
    only_a_month_not_recorded::<ArrivalSpread>("stats.arrival_spread");
}

/// Property: a relay or month with no id check answers `"items": []`, a page that reads, prints again to the same
/// bytes and validates. Source of truth: api.md#pagination (`items` is a list, of any length).
#[test]
fn spot_checks_empty_page() {
    empty_page("stats.spot_checks", &["items"]);
}

/// Property: a filter of recorded months with no deletion request answers `"items": []`, a page that reads, prints
/// again to the same bytes and validates, and is not the page of a month not recorded. Source of truth:
/// api.md#pagination and rule 7 of statistics.md#rules.
#[test]
fn deletion_compliance_empty_page() {
    empty_page("stats.deletion_compliance", &["items"]);
    only_a_month_not_recorded::<DeletionCompliance>("stats.deletion_compliance");
}

/// Property: a filter of recorded months with no event answers `"items": []`, a page that reads, prints again to the
/// same bytes and validates, and is not the page of a month not recorded. Source of truth: api.md#pagination and
/// rule 7 of statistics.md#rules.
#[test]
fn no_holder_left_empty_page() {
    empty_page("stats.no_holder_left", &["items"]);
    only_a_month_not_recorded::<NoHolderLeft>("stats.no_holder_left");
}

/// Property: a filter of recorded months with no expected event answers `"items": []` and `"authors": []` (no item,
/// so no cell), a page that reads, prints again to the same bytes and validates, and is not the page of a month not
/// recorded. Source of truth: api.md#pagination and rule 7 of statistics.md#rules.
#[test]
fn selective_absence_empty_page() {
    empty_page("stats.selective_absence", &["items", "authors"]);
    only_a_month_not_recorded::<SelectiveAbsence>("stats.selective_absence");
}

/// Property: a page of selective absence whose items have no cell past the thresholds, the common case, answers
/// `"authors": []` beside its items: it reads, prints again to the same bytes and validates. Source of truth:
/// api.md#res-stats (`authors`, the cells that pass the thresholds of statistics.md#selective-absence).
#[test]
fn selective_absence_no_author_cell() {
    empty_page("stats.selective_absence", &["authors"]);
}

/// Property: the slot of `cite` of a v0.8 or v0.10 question is the `params` of its answer as printed: each `name
/// value` pair in the order of `params`, each number in the form that `params` prints, or `params none` for `{}`.
/// Source of truth: the `params` object of each golden that has one, and `params` printed by serde_json with shares at
/// the edge of their form (`1.0`, `1e-7`), each read key by key in its order.
#[test]
fn v08_params_slot_is_params() {
    let pairs = |params: Ordered| -> String {
        let Ordered::Object(entries) = params else {
            panic!("params is an object: {params:?}")
        };
        if entries.is_empty() {
            return "params none".to_owned();
        }
        entries
            .into_iter()
            .map(|(name, value)| {
                let Ordered::Leaf(value) = value else {
                    panic!("{name}: {value:?}")
                };
                format!(
                    "{name} {}",
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned)
                )
            })
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let mut read = 0;
    // the names of the summary are the filter of its line, not its slot
    let names = DOCUMENTS.iter().map(|d| d.name);
    for name in names.filter(|name| *name != "stats.summary") {
        let text = golden(name);
        let Ordered::Object(entries) = serde_json::from_str(&text).unwrap() else {
            panic!("{name}: not an object")
        };
        let Some((_, params)) = entries.into_iter().find(|(k, _)| k == "params") else {
            continue;
        };
        let typed: Value = serde_json::from_str(&round_trip(name, &text).unwrap()).unwrap();
        assert_eq!(
            params_slot(&typed["params"]).unwrap(),
            pairs(params),
            "{name}"
        );
        read += 1;
    }
    assert!(
        read >= 7,
        "the goldens of the v0.8 and v0.10 questions: {read}"
    );
    // No object, no slot: never `params none`.
    assert!(params_slot(&20).is_err());
    for network in [
        None,
        Some(Network::Clearnet),
        Some(Network::Tor),
        Some(Network::I2p),
        Some(Network::Loki),
    ] {
        let params = RelayReachParams {
            days: 7,
            min_checks: 0,
            network,
        };
        let text = serde_json::to_string(&params).unwrap();
        assert_eq!(
            params_slot(&params).unwrap(),
            pairs(serde_json::from_str(&text).unwrap()),
            "{text}"
        );
    }
    for (author_share, relay_share) in [
        (1.0, 1e-7),
        (0.9, 0.1),
        (0.5, 0.0),
        (0.123_456_789_012_345_67, 2.5e-300),
    ] {
        let params = SelectiveAbsenceParams {
            author_share,
            relay_share,
        };
        let text = serde_json::to_string(&params).unwrap();
        assert_eq!(
            params_slot(&params).unwrap(),
            pairs(serde_json::from_str(&text).unwrap()),
            "{text}"
        );
    }
    assert_eq!(
        params_slot(&SelectiveAbsenceParams {
            author_share: 1.0,
            relay_share: 1e-7
        })
        .unwrap(),
        "author_share 1.0 · relay_share 1e-7"
    );
}

/// Property: the examples of the v0.10 documents in the specification read into their types and are written back with
/// the same keys in the same order and the same values, and are valid under the schemas: the author of
/// api.md#res-author with its rank, counts and follows gained and lost, and the estimate of `rank?from=`. The numbers
/// of an example fit the ranking they name: each `rank` is the scale of its score, `walks` is the number of
/// `core::rank`, and the hash of the seeds is the one of their keys. Source of truth: the text of api.md, and
/// nip19 and SHA-256 for the seeds.
#[test]
fn v010_examples_round_trip() {
    let text = example(
        "api.md",
        "res-author",
        "$ curl -s http://localhost:7070/v1/authors/",
    );
    let author = golden("author");
    if let Err(e) = fills(
        &elided(&text),
        &serde_json::from_str(&author).unwrap(),
        "author",
    ) {
        panic!("the golden author is not the example of api.md#res-author: {e}");
    }
    reads_back("author", &author);

    let section = section("api.md", "res-rank");
    let block = &section[section.find("```json\n").unwrap() + 8..];
    let estimate = block[..block.find("\n```").unwrap()].replace(", … ]", " ]");
    reads_back("rank_estimate", &estimate);

    let estimate: Value = serde_json::from_str(&estimate).unwrap();
    assert_eq!(estimate["walks"], WALKS.get());
    let fits = |item: &Value, nodes: &Value, max: &Value| {
        let nodes = u32::try_from(nodes.as_u64().unwrap()).unwrap();
        let score = item["score"].as_f64().unwrap();
        let rank = scale(score, nodes, max.as_f64().unwrap());
        assert_eq!(item["rank"], rank, "{item}");
    };
    for item in estimate["items"].as_array().unwrap() {
        fits(
            item,
            &estimate["run"]["nodes"],
            &estimate["items"][0]["score"],
        );
    }
    let run: Value = serde_json::from_str(&golden("rank")).unwrap();
    for item in run["items"].as_array().unwrap() {
        fits(item, &run["nodes"], &run["max_score"]);
    }
    let author: Value = serde_json::from_str(&author).unwrap();
    fits(&author["rank"], &run["nodes"], &run["max_score"]);

    // The author names the run of the golden rank, in the keys that both have.
    for (key, value) in author["rank"]["run"].as_object().unwrap() {
        assert_eq!(*value, run[key], "{key}");
    }
    let mut hash = Sha256::new();
    for seed in run["seeds"].as_array().unwrap() {
        let Ok(nip19::Input::Author(key)) = nip19::decode(seed.as_str().unwrap()) else {
            panic!("{seed} is no npub")
        };
        hash.update(key.0);
    }
    assert_eq!(run["seeds_hash"], hex::encode(hash.finalize()));
}

/// Property: the ranking and the estimate are two documents: a run with no page, an estimate with a run number or with
/// another meaning, one read as the other, and a key that a document lacks are refused by the type and by the schema;
/// `service_key` is absent, never `null`, while NIP-85 publication is off, and a run with no key above `min_rank` has an
/// empty list. Source of truth: api.md#res-rank.
#[test]
fn rank_forms() {
    let (off, back) = golden_with("rank", |d| {
        d.as_object_mut().unwrap().remove("service_key");
        d["items"] = json!([]);
        d["next"] = Value::Null;
    });
    assert_eq!(back, Ok(off.clone()));
    assert_eq!(schema_errors("rank", &off), Vec::<String>::new());

    let section = section("api.md", "res-rank");
    let block = &section[section.find("```json\n").unwrap() + 8..];
    let estimate: Value =
        serde_json::from_str(&block[..block.find("\n```").unwrap()].replace(", … ]", " ]"))
            .unwrap();
    let run: Value = serde_json::from_str(&golden("rank")).unwrap();
    let mut bad = vec![("rank", estimate.clone()), ("rank_estimate", run.clone())];
    for key in ["run", "as_of", "seeds", "l1", "converged", "items", "plan"] {
        let mut doc = run.clone();
        doc.as_object_mut().unwrap().remove(key);
        bad.push(("rank", doc));
    }
    for key in ["meaning", "from", "run", "walks", "visits", "items"] {
        let mut doc = estimate.clone();
        doc.as_object_mut().unwrap().remove(key);
        bad.push(("rank_estimate", doc));
    }
    for (path, value) in [
        ("/run", json!(412)),
        ("/meaning", json!("a score")),
        ("/walks", json!("1000000")),
        ("/items/0/rank", json!(300)),
    ] {
        let mut doc = estimate.clone();
        *doc.pointer_mut(path).unwrap() = value;
        bad.push(("rank_estimate", doc));
    }
    for (name, doc) in bad {
        assert!(round_trip(name, &doc.to_string()).is_err(), "{doc}");
        assert!(!schema_errors(name, &doc).is_empty(), "{doc}");
    }
}

/// The quoted words after `marker` in a section, up to the end of the sentence or of the clause.
fn quoted_words(anchor: &str, marker: &str, until: &str) -> Vec<String> {
    let text = section("api.md", anchor);
    between(&text, marker, until)
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// Property: `rank_state` of the author and `surfaces.rank`, `search` and `nip85` of the meta document are the words of
/// the specification, each one reads and is written back, and no other string reads; an author without a rank keeps
/// `"rank": null` and says its state, and one with a rank has no `rank_state`. Source of truth: the lists of words in
/// api.md#res-author and api.md#res-meta, parsed here.
#[test]
fn rank_state_words() {
    fn words<T: DeserializeOwned + Serialize + schemars::JsonSchema>(want: &[String]) {
        assert_eq!(
            BTreeSet::from_iter(words_of::<T>()),
            BTreeSet::from_iter(want.iter().cloned())
        );
        for word in want {
            let read: T = serde_json::from_value(json!(word)).unwrap();
            assert_eq!(serde_json::to_value(&read).unwrap(), json!(word));
        }
        for other in ["", "none", "no seeds", "ready ", "served and pushed", "on"] {
            assert!(
                serde_json::from_value::<T>(json!(other)).is_err(),
                "{other}"
            );
        }
        assert!(serde_json::from_value::<T>(Value::Null).is_err());
    }
    let states = quoted_words("res-author", "a `rank_state` ", ". A run that does not");
    assert_eq!(states.len(), 6, "{states:?}");
    words::<RankState>(&states);
    let ranks = quoted_words("res-meta", "; `rank` is ", "; `nip66`");
    assert_eq!(ranks.len(), 7, "{ranks:?}");
    words::<RankSurface>(&ranks);
    let search = quoted_words("res-meta", "`search` is ", ";");
    assert_eq!(search.len(), 3, "{search:?}");
    words::<SearchSurface>(&search);
    let nip85 = quoted_words("res-meta", "; `nip85` is ", ". Provenance");
    assert_eq!(nip85.len(), 4, "{nip85:?}");
    words::<Nip85Surface>(&nip85);

    for state in &states {
        let (doc, back) = golden_with("author", |d| {
            d["rank"] = Value::Null;
            d["rank_state"] = json!(state);
        });
        assert_eq!(back, Ok(doc.clone()), "{state}");
        assert_eq!(schema_errors("author", &doc), Vec::<String>::new());
    }
    let (doc, back) = golden_with("author", |d| d["rank_state"] = json!("ready"));
    assert!(back.is_err());
    assert!(!schema_errors("author", &doc).is_empty());
    let back = round_trip("author", &golden("author")).unwrap();
    assert!(!back.contains("rank_state"), "{back}");

    for (word, reads) in [("no_seeds", true), ("no seeds", false)] {
        let (doc, back) = golden_with("meta", |d| d["surfaces"]["rank"] = json!(word));
        assert_eq!(back.is_ok(), reads, "{word}");
        assert_eq!(schema_errors("meta", &doc).is_empty(), reads, "{word}");
    }

    // The ranking in the status document says the same word.
    let rank = json!({
        "state": "ready",
        "in_force": 412,
        "last": { "run": 413, "as_of": "2026-12-09", "passes": 256, "converged": false },
        "over": { "as_of": "2026-12-10", "nodes": 6_728_225, "edges": 50_676_898, "need_bytes": 364_184_992,
                  "bound_bytes": 250_000_000 },
        "due_ms": null
    });
    let (doc, back) = golden_with("status", |d| d["roles"]["maintain"]["rank"] = rank.clone());
    assert_eq!(back, Ok(doc.clone()));
    assert_eq!(schema_errors("status", &doc), Vec::<String>::new());
    let (_, back) = golden_with("status", |d| {
        d["roles"]["maintain"]["rank"] = rank.clone();
        d["roles"]["maintain"]["rank"]["state"] = json!("not_in_graph");
    });
    assert!(back.is_err());
}

/// Property: each measured count of the author that is not known is `null`, named in `missing`, never `0`. Source of
/// truth: api.md#conventions ("Unknown is not zero", "Missing words") and the keys of `counts` in api.md#res-author.
#[test]
fn author_counts_unknown_is_null() {
    let author: Value = serde_json::from_str(&golden("author")).unwrap();
    for key in author["counts"].as_object().unwrap().keys() {
        if key != "as_of" {
            null_with_word(
                "author",
                |_| {},
                &[&format!("/counts/{key}")],
                "not_measured",
            );
        }
    }
    null_with_word("author", |_| {}, &["/follows_change"], "not_measured");
}

/// Property: the setup gap of the ranking has the words of the `setup` line: `ranking off`. Source of truth: the id in
/// api.md#res-status and the line of deploy.md#setup-gaps.
#[test]
fn ranking_setup_gap() {
    let gap = json!({ "id": "ranking", "state": "off",
                      "fix": ["set [rank] seeds, for example your own key"] });
    assert!(section("api.md", "res-status").contains("from v0.10 `ranking`: no `[rank] seeds`"));
    let line = section("deploy.md", "setup-gaps");
    assert!(line.contains("ranking off: set [rank] seeds, for example your own key"));
    let (doc, back) = golden_with("status", |d| d["setup"] = json!([gap]));
    assert_eq!(back, Ok(doc.clone()));
    assert_eq!(schema_errors("status", &doc), Vec::<String>::new());
}

/// Property: `meaning` of each v0.10 document has only the words of the section of its table (for the relay reach the
/// opening line and the start of its two list items, without their markup), and the receipts read "unverified". Source
/// of truth: the text of docs/spec/statistics.md, and api.md#res-stats for the word.
#[test]
fn v010_words_of_their_sections() {
    for (name, anchor) in [
        ("stats.relay_reach", "relay-reach"),
        ("stats.zaps", "zap-month"),
    ] {
        let doc: Value = serde_json::from_str(&golden(name)).unwrap();
        let meaning = doc["meaning"].as_str().unwrap();
        let text = without_links(&section("statistics.md", anchor)).replace(['*', '`'], "");
        for sentence in meaning.trim_end_matches('.').split(". ") {
            assert!(text.contains(sentence), "{name}: {sentence}");
        }
    }
    assert!(section("api.md", "res-stats").contains("`zaps` says \"unverified\""));
    let zaps: Value = serde_json::from_str(&golden("stats.zaps")).unwrap();
    assert!(zaps["meaning"].as_str().unwrap().contains("unverified"));
    let (doc, back) = golden_with("stats.zaps", |d| d["verified"] = json!(true));
    assert!(back.is_err(), "no answer is verified");
    assert!(!schema_errors("stats.zaps", &doc).is_empty());
}

/// Property: `reachable_share` of a relay is `reachable_s / (reachable_s + unreachable_s)`, and `null`, never `0`, under
/// `min_checks` checks and with no judged second; another value, a relay twice and a unit in the place of the share
/// are refused; unknown and refused seconds change nothing. Source of truth: statistics.md#relay-reach, by hand.
#[test]
fn relay_reach_rows() {
    let reach = |edit: &dyn Fn(&mut Value)| golden_with("stats.relay_reach", |d| edit(d));
    let item = |reachable: u64, unreachable: u64, checks: u64, share: Value| {
        move |d: &mut Value| {
            let item = &mut d["items"][0];
            item["reachable_s"] = json!(reachable);
            item["unreachable_s"] = json!(unreachable);
            item["checks"] = json!(checks);
            item["reachable_share"] = share.clone();
        }
    };
    for (reachable, unreachable, checks, share) in [
        (3, 1, 5, json!(0.75)),
        (0, 7, 5, json!(0.0)),
        (7, 0, 5, json!(1.0)),
        (3, 1, 4, Value::Null),
        (0, 0, 1000, Value::Null),
    ] {
        let edit = item(reachable, unreachable, checks, share.clone());
        let (doc, back) = reach(&edit);
        assert_eq!(back, Ok(doc), "{share}");
        for wrong in [json!(0.5), json!(75.0), Value::Null, json!(0.0)] {
            if wrong != share {
                let edit = item(reachable, unreachable, checks, wrong.clone());
                assert!(reach(&edit).1.is_err(), "{wrong} for {share}");
            }
        }
    }
    // Another `min_checks` measures the relay with 3 checks, from the same seconds.
    let (_, back) = reach(&|d| d["params"]["min_checks"] = json!(3));
    assert!(back.is_err(), "a relay with 3 checks is measured now");
    let (doc, back) = reach(&|d| {
        d["params"]["min_checks"] = json!(3);
        d["items"][2]["reachable_share"] = json!(1.0);
    });
    assert_eq!(back, Ok(doc));
    let (_, back) = reach(&|d| {
        d["items"][0]["reachable_s"] = json!(u64::MAX);
        d["items"][0]["unreachable_s"] = json!(1);
    });
    assert!(back.is_err(), "seconds past u64");
    let (_, back) = reach(&|d| d["items"][1]["relay"] = d["items"][0]["relay"].clone());
    assert!(back.is_err(), "a relay twice");

    // No relay, every network, and the census off: an empty list and `not_measured` stay apart.
    let (doc, back) = reach(&|d| {
        d["items"] = json!([]);
        d["params"].as_object_mut().unwrap().remove("network");
    });
    assert_eq!(back, Ok(doc.clone()));
    assert_eq!(
        schema_errors("stats.relay_reach", &doc),
        Vec::<String>::new()
    );
    null_with_word("stats.relay_reach", |_| {}, &["/items"], "not_measured");
}

/// Property: a sum of receipts has its median: `null` exactly when no receipt counts, never `0` and never above the
/// sum; a target twice in a month is refused; an empty period has no share, and the kind at `skip` no list. A month with
/// no number has unknown receipts, stands alone in its month, and each number is `null` with its word: never a `0`, one of
/// them alone, or a word that is not there. Source of truth: statistics.md#zap-month and the bullets of api.md#res-stats,
/// by hand.
#[test]
fn zaps_rows() {
    let numbers = [
        "receipts",
        "msat",
        "p50_msat",
        "invalid",
        "repeated",
        "implausible",
        "self",
        "receiver_signed",
    ];
    let unknown = |edit: &dyn Fn(&mut Value)| {
        golden_with("stats.zaps", |d| {
            let item = &mut d["items"][0];
            (item["month"], item["unknown"]) = (json!("2026-10"), json!(2));
            item["target"] = Value::Null;
            for number in numbers {
                (item[number], item["missing"][number]) = (Value::Null, json!("not_measured"));
            }
            edit(item);
        })
    };
    let (doc, back) = unknown(&|_| ());
    assert_eq!(back, Ok(doc.clone()));
    assert_eq!(schema_errors("stats.zaps", &doc), Vec::<String>::new());
    for number in numbers {
        let zero = if ["self", "receiver_signed"].contains(&number) {
            json!({ "count": 0, "msat": 0 })
        } else {
            json!(0)
        };
        assert!(
            unknown(&|item| item[number] = zero.clone()).1.is_err(),
            "{number}: 0"
        );
        let silent = unknown(&|item| {
            item["missing"].as_object_mut().unwrap().remove(number);
        });
        assert!(silent.1.is_err(), "{number}: no word");
    }
    let wrong: [&dyn Fn(&mut Value); 3] = [
        &|item| item["unknown"] = json!(0),
        &|item| item["missing"]["msat"] = json!("not_recorded"),
        // the other items are of this month
        &|item| item["month"] = json!("2026-11"),
    ];
    for edit in wrong {
        let (doc, back) = unknown(edit);
        assert!(back.is_err(), "{}", doc["items"][0]);
    }
    let zaps = |receipts: u64, msat: u64, median: Value| {
        golden_with("stats.zaps", |d| {
            let item = &mut d["items"][0];
            item["receipts"] = json!(receipts);
            item["msat"] = json!(msat);
            item["p50_msat"] = median;
        })
    };
    for (receipts, msat, median) in [
        (1, 21_000, json!(21_000)),
        (2, 21_001, json!(1)),
        (0, 0, Value::Null),
    ] {
        let (doc, back) = zaps(receipts, msat, median);
        assert_eq!(back, Ok(doc));
    }
    for (receipts, msat, median) in [
        (1, 21_000, Value::Null),
        (1, 21_000, json!(21_001)),
        (0, 0, json!(0)),
        (0, 21_000, Value::Null),
    ] {
        let (doc, back) = zaps(receipts, msat, median);
        assert!(back.is_err(), "{}", doc["items"][0]);
    }
    let twice = |target_type: &'static str| {
        golden_with("stats.zaps", |d| {
            d["items"][1]["target"] = d["items"][0]["target"].clone();
            d["items"][1]["target_type"] = json!(target_type);
        })
    };
    assert!(twice("p").1.is_err(), "a target twice");
    for other in ["e", "P"] {
        let (doc, back) = twice(other);
        assert_eq!(back, Ok(doc), "{other}");
    }
    assert!(twice("a").1.is_err(), "no such target type");
    let (doc, back) = golden_with("stats.zaps", |d| {
        d["items"] = json!([]);
        d["top10_signer_share"] = Value::Null;
    });
    assert_eq!(back, Ok(doc.clone()));
    assert_eq!(schema_errors("stats.zaps", &doc), Vec::<String>::new());
    for word in ["not_collected", "not_measured"] {
        null_with_word(
            "stats.zaps",
            |_| {},
            &["/items", "/top10_signer_share"],
            word,
        );
    }
}

mod problem {
    use std::collections::{BTreeMap, BTreeSet};

    use bigbrotr_core::doc::{ProblemDoc, ProblemType};
    use serde_json::{Value, json};

    use super::{Ordered, schema_errors, spec};

    /// The golden problem of each type, one per line, in the order of the tables of api.md#errors.
    const GOLDEN: &str = include_str!("problems.jsonl");

    /// The type and the status of each row of the two tables of api.md#errors, a row with several types once for each.
    fn table() -> Vec<(String, u16)> {
        let text = spec("api.md");
        let start = text.find("<a id=\"errors\"></a>").unwrap();
        let section = &text[start..start + text[start..].find("<a id=\"access\"></a>").unwrap()];
        let mut out = Vec::new();
        for row in section.lines().filter(|l| l.starts_with("| `")) {
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            let status: u16 = cells[2]
                .parse()
                .unwrap_or_else(|_| panic!("one status per row: {row}"));
            for name in cells[1].split(", ") {
                out.push((name.trim_matches('`').to_owned(), status));
            }
        }
        out
    }

    /// The fields that api.md#errors gives to a type beside those of every problem.
    fn fields(name: &str) -> &'static [&'static str] {
        match name {
            "invalid-filter" => &["errors"],
            "cut-not-kept" => &["as_of", "available", "methods"],
            "not-found" => &["what"],
            "query-too-broad" => &["budget", "estimate", "fits"],
            "token-scope" => &["needs"],
            "rate-limited" => &["quota", "retry_after_s"],
            "index-incomplete" => &["insert_days", "progress", "retry_after_s"],
            "search-building" => &["progress", "retry_after_s"],
            // `over` is there with the state `over_memory_bound` only
            "rank-unavailable" => &["state", "last", "retry_after_s"],
            "busy" => &["retry_after_s"],
            "store-unavailable" => &["engine", "address"],
            "statistics-unavailable" => &["first_count", "retry_after_s"],
            _ => &[],
        }
    }

    /// Property (`problem::fields_of_each_type`): the golden problem of each type is valid under the schema and has the
    /// fields of every problem and those of its type, no other. Source of truth: the text of each type in
    /// api.md#errors, as `fields` has it by hand, and the golden lines, written by hand.
    #[test]
    fn fields_of_each_type() {
        for line in GOLDEN.lines() {
            let value: Value = serde_json::from_str(line).unwrap();
            let name = value["type"].as_str().unwrap();
            let name = name.strip_prefix("/docs/problems#").unwrap();
            let errors = schema_errors("problem", &value);
            assert_eq!(errors, Vec::<String>::new(), "{name}");
            let keys = value.as_object().unwrap().keys().map(String::as_str);
            let mut want = BTreeSet::from(["format", "type", "title", "status", "detail", "fix"]);
            want.extend(fields(name));
            assert_eq!(keys.collect::<BTreeSet<_>>(), want, "{name}");
        }
    }

    /// Property: a problem has the type and the one status of its row, whatever made it; the code has each type of the
    /// two tables and no other; the golden problem of each type comes back unchanged; `what`, `available`, `recipe` and
    /// `methods` take their documented values and refuse another. Source of truth: the tables of api.md#errors, read as
    /// text, and the golden lines, written by hand.
    #[test]
    fn one_status_per_type() {
        let table = table();
        let rows: BTreeMap<&str, u16> = table.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        for (name, status) in &table {
            assert_eq!(rows[name.as_str()], *status, "{name} has two statuses");
        }
        let code: BTreeMap<&str, u16> = ProblemType::ALL
            .iter()
            .map(|t| (t.name(), t.status()))
            .collect();
        assert_eq!(code.len(), ProblemType::ALL.len());
        assert_eq!(code, rows);

        let mut seen = BTreeSet::new();
        for line in GOLDEN.lines() {
            let doc: ProblemDoc = serde_json::from_str(line).unwrap();
            let name = doc.kind.strip_prefix("/docs/problems#").unwrap();
            assert_eq!(doc.status, rows[name], "{name}");
            let back = serde_json::to_string(&doc).unwrap();
            assert_eq!(
                serde_json::from_str::<Ordered>(&back).unwrap(),
                serde_json::from_str::<Ordered>(line).unwrap(),
                "{name}"
            );
            seen.insert(name.to_owned());
        }
        assert_eq!(seen, rows.keys().map(|n| (*n).to_owned()).collect());

        let of = |name: &str| -> Value {
            let line = GOLDEN
                .lines()
                .find(|l| l.contains(&format!("problems#{name}\"")))
                .unwrap();
            serde_json::from_str(line).unwrap()
        };
        let takes = |value: &Value| {
            let read = serde_json::from_value::<ProblemDoc>(value.clone());
            let valid = schema_errors("problem", value).is_empty();
            assert_eq!(read.is_ok(), valid, "{value}: {read:?}");
            if let Ok(doc) = read {
                assert_eq!(serde_json::to_value(&doc).unwrap(), *value);
            }
            valid
        };
        for (what, taken) in [
            (json!("event"), true),
            (json!("coordinate"), true),
            (json!("author"), true),
            (json!("relay"), true),
            (json!("question"), true),
            (json!("backup"), true),
            (json!("route"), true),
            (json!("address"), false),
            (json!("Event"), false),
            (json!(""), false),
            (Value::Null, false),
        ] {
            let mut problem = of("not-found");
            problem["what"] = what.clone();
            assert_eq!(takes(&problem), taken, "{what}");
        }
        // `null`: a question with no kept day; an absent key: a problem of another type.
        let kept = of("cut-not-kept");
        for (key, value, taken) in [
            ("available", Value::Null, true),
            (
                "available",
                json!({ "from": "2026-12-09", "to": "2026-12-09", "month_ends": [] }),
                true,
            ),
            ("available", json!({ "from": "2026-12-09" }), false),
            ("available", json!([]), false),
            ("as_of", Value::Null, false),
            ("as_of", json!(20_796), false),
            ("methods", Value::Null, false),
            ("recipe", json!(12), true),
            ("recipe", Value::Null, false),
            ("recipe", json!("12"), false),
        ] {
            let mut problem = kept.clone();
            problem[key] = value.clone();
            assert_eq!(takes(&problem), taken, "{key}: {value}");
        }
    }
}

/// Property: the words of how far back history is name the month and what comes next. Only `done` with no hole says
/// that it is all; a hole of one second is named, in its length; a state that is over says so with its day, and a relay
/// of which collect says nothing claims nothing. Source of truth: the forms of docs/spec/api.md#history; the months by
/// `date -u -d @<t>`.
#[test]
fn history_reach_words() {
    use HistoryState as S;
    // 2025-10-05, 2021-03-04 and 2024-01-01
    let (oct, mar, jan) = (1_759_622_400, 1_614_816_000, 1_704_067_200);
    // 2026-12-26 23:59:59.900
    let at = 1_798_329_599_900;
    let of =
        |state: Option<S>, t_from: Option<u64>, uncovered_s: u64, oldest_event: Option<u64>| {
            HistoryReach {
                state,
                state_ms: state.map(|_| at),
                t_from,
                uncovered_s: t_from.map(|_| uncovered_s),
                oldest_event,
            }
            .to_string()
        };
    let hole = 3 * 86_400 + 4 * 3_600;
    for (state, from, uncovered, oldest, want) in [
        (
            S::Asking,
            Some(oct),
            0,
            Some(mar),
            "back to 2025-10, still asking",
        ),
        (
            S::Asking,
            Some(oct),
            hole,
            None,
            "back to 2025-10, but for 3 d 4 h, still asking",
        ),
        (S::Asking, None, 0, Some(mar), "nothing yet, still asking"),
        // a new hole in what was read down to the start
        (
            S::Asking,
            Some(0),
            60,
            Some(mar),
            "back to 2021-03, but for 1 min, still asking",
        ),
        (
            S::Asking,
            Some(0),
            0,
            None,
            "back to the start, still asking",
        ),
        (
            S::Stopped,
            Some(oct),
            0,
            None,
            "back to 2025-10, stopped, as of 2026-12-26",
        ),
        (S::Done, Some(0), 0, Some(mar), "all of it, from 2021-03"),
        (S::Done, Some(0), 0, None, "all of it, from the start"),
        (S::Done, Some(0), 1, Some(mar), "from 2021-03, but for 1 s"),
        (
            S::Done,
            Some(jan),
            0,
            Some(mar),
            "all that is asked, from 2024-01",
        ),
        (
            S::Done,
            Some(jan),
            hole,
            Some(mar),
            "from 2024-01, but for 3 d 4 h",
        ),
        (S::Done, None, 0, None, "all that is asked"),
        (
            S::RefusedAge,
            Some(oct),
            0,
            None,
            "back to 2025-10, the relay refuses the rest",
        ),
        (
            S::RefusedAge,
            None,
            0,
            None,
            "nothing, the relay refuses the rest",
        ),
        (
            S::RefusedAuth,
            Some(oct),
            0,
            None,
            "back to 2025-10, the relay asks for a login for the rest",
        ),
        (
            S::RefusedSize,
            Some(oct),
            0,
            None,
            "back to 2025-10, the relay refuses the rest as too large",
        ),
        (
            S::DepthLimit,
            Some(oct),
            0,
            None,
            "back to 2025-10, the relay leaves events out of the rest",
        ),
        (
            S::NotAsked,
            Some(oct),
            0,
            None,
            "back to 2025-10, not asked for more",
        ),
        (S::NotAsked, None, 0, None, "not asked"),
    ] {
        assert_eq!(
            of(Some(state), from, uncovered, oldest),
            want,
            "{state:?} {from:?}"
        );
        assert_eq!(
            want.starts_with("all"),
            state == S::Done && uncovered == 0,
            "{want}"
        );
    }
    assert_eq!(of(None, Some(oct), 0, Some(mar)), "back to 2025-10");
    assert_eq!(HistoryReach::default().to_string(), "not asked");
}

/// Property: how far the past is counts every collected relay, so the second number is the same while more relays get
/// their class; what is begun is named while something is left, and then the relays that history does not ask. Source of
/// truth: the sums by hand.
#[test]
fn history_of_every_collected_relay() {
    let of = |history, history_done, history_begun| {
        let relays = CollectRelays {
            live: 593,
            beyond_live_budget: 30,
            beyond_traffic: 20,
            no_live: NoLiveRelays {
                auth_required: 4,
                blocked: 1,
                broad_filters_refused: 2,
            },
            connecting: 40,
            first_dial: 40,
            first_dial_s: None,
            spent: 1,
            backoff: 3,
            paused: 2,
            refusing: 2,
            history,
            history_done,
            history_begun,
        };
        assert_eq!(relays.collected(), 698);
        relays.history_words(|n| n.to_string())
    };
    assert_eq!(of(0, 0, 0), "no relay is asked for its past so far");
    assert_eq!(of(20, 0, 0), "0 of 698 relays done, 0 begun");
    assert_eq!(of(357, 0, 357), "0 of 698 relays done, 357 begun");
    assert_eq!(of(650, 600, 48), "600 of 698 relays done, 48 begun");
    assert_eq!(of(650, 650, 0), "650 of 698 relays done, 48 not asked");
    assert_eq!(of(698, 698, 0), "698 of 698 relays done");
}
