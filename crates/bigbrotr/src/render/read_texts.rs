//! The texts of the read commands on the documents of docs/spec/api.md, and their reference screens.

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{
    ArrivalSpreadDoc, AuthorDoc, AuthorVolumeDoc, AuthorsDoc, CitedDoc, CoverageDoc,
    DeletionComplianceDoc, DeletionsDoc, EventsDoc, FirstCount, KindRange, KindsDoc, Missing,
    MissingWord, NoHolderLeftDoc, OneGroupDoc, OverlapDoc, Period, RankDoc, RankEstimateDoc,
    RelayCensusDoc, RelayReachDoc, ReplicationDoc, SelectiveAbsenceDoc, SpotChecksDoc,
    StatsDelayDoc, StatsEventsDoc, StatsIndexDoc, StatsRelayDoc, StatsSummaryDoc, Zaps, ZapsDoc,
};
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_query::ReadError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::examples::golden;
use super::form::{DASH, Listing};
use super::screen::{WIDTH, width};
use super::screens::{DETAIL, PIPE, Reference, TTY};
use super::stats::Paged;
use super::{author, coverage, kinds, query, rank, stats};
use crate::cli::Style;

const CITE: Style = Style { cite: true, ..TTY };

fn of_author(doc: &AuthorDoc, style: &Style) -> String {
    // The command makes the npub from the key that it asked for. The rules of every screen spoil the key of the document.
    let key = hex::decode(&doc.pubkey)
        .ok()
        .and_then(|key| key.try_into().ok());
    let npub = key.map_or(String::new(), |key| encode(&Input::Author(PubKey(key))));
    author::author(doc, &npub, style)
}

fn of_events(doc: &EventsDoc, style: &Style) -> String {
    query::events(doc, 100, style, &mut Listing::default())
}

fn of_rank(doc: &RankDoc, style: &Style) -> String {
    rank::rank(doc, style, &mut Listing::default())
}

fn of_coverage(doc: &CoverageDoc, style: &Style) -> String {
    coverage::coverage(doc, style, &mut Listing::default())
}

fn page<D: Paged>(doc: &D, style: &Style) -> String {
    stats::answer(doc, style, &mut Listing::default())
}

/// The example document of `name` with `change` made to it.
fn changed<D: Serialize + DeserializeOwned>(name: &str, change: impl FnOnce(&mut Value)) -> D {
    let mut doc = serde_json::to_value(golden::<D>(name)).unwrap();
    change(&mut doc);
    serde_json::from_value(doc).unwrap()
}

/// The arrival spread in the first week of an installation.
fn first_spread() -> ArrivalSpreadDoc {
    changed("stats.arrival_spread", |doc| {
        (doc["items"], doc["missing"]) = (Value::Null, json!({ "items": "not_yet" }));
        (doc["first_day"], doc["not_recorded"]) = ("2026-12-17".into(), json!([]));
    })
}

/// A page of a client that reads an hour behind.
fn page_by_arrival() -> EventsDoc {
    let mut page = events_page();
    for item in page.items.iter_mut().flatten() {
        item.arrived_ms = Some(1_810_281_504_250);
    }
    page.behind_ms = Some(3_695_750);
    page
}

fn events_page() -> EventsDoc {
    let author = "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1";
    let item = |at: u64, kind: u16, level: &str, content: &str| {
        json!({ "event": { "id": "7c0f3e91".repeat(8), "pubkey": author, "created_at": at, "kind": kind, "tags": [],
                           "content": content, "sig": "00".repeat(64) },
                "level": level,
                "marks": { "deletion_requested": false, "expired": false, "vanish_requested": false, "replaced": false } })
    };
    serde_json::from_value(json!({
        "format": "bigbrotr.events/1",
        "items": [
            item(1_810_285_101, 1, "full", "first light from the relay in the attic. bigbrotr on an old laptop"),
            item(1_810_278_729, 7, "full", "+"),
            item(1_810_234_964, 30_078, "full", "app data"),
        ],
        "skipped_kinds": [], "untagged_kinds": [], "restricted_kinds": [], "missing": {}, "until": 1_810_286_159, "next": "eyJrIjpbMTgxMDIzNDk2NCwiN2MwZjNlOTFhMmI0YzVkNmU3ZjgwOTEyYTNiNGM1ZDYiXX0",
        "plan": "by_author", "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 1_810_285_200_000_i64,
        "links": { "self": null }
    }))
    .unwrap()
}

// Property: each text is a function of its document: the one written as JSON and read back prints the same, on a terminal
// and in a pipe, and is not empty. Source of truth: docs/spec/cli.md#rules.
#[test]
fn text_renders_from_document() {
    fn same<D: Serialize + DeserializeOwned>(name: &str, doc: &D, text: fn(&D, &Style) -> String) {
        let saved: D = serde_json::from_str(&serde_json::to_string(doc).unwrap()).unwrap();
        for style in [&TTY, &PIPE] {
            assert_eq!(text(doc, style), text(&saved, style), "{name}");
            assert!(!text(doc, style).is_empty(), "{name}");
        }
    }
    same("author", &golden("author"), of_author);
    same("coverage --by month", &golden("coverage"), of_coverage);
    same("coverage --by relay", &by_relay(), of_coverage);
    same("query", &events_page(), of_events);
    same("query --sort arrived_ms", &page_by_arrival(), of_events);
    same("query --count", &golden("count"), query::count);
    same(
        "stats events",
        &golden::<StatsEventsDoc>("stats.events"),
        page,
    );
    same(
        "stats replication",
        &golden::<ReplicationDoc>("stats.replication"),
        page,
    );
    same(
        "stats authors",
        &golden::<AuthorsDoc>("stats.authors"),
        page,
    );
    same(
        "stats author-volume",
        &golden::<AuthorVolumeDoc>("stats.author_volume"),
        page,
    );
    same("stats cited", &golden::<CitedDoc>("stats.cited"), page);
    same("stats delay", &golden::<StatsDelayDoc>("stats.delay"), page);
    same("rank", &golden("rank"), of_rank);
    same("rank --from", &golden("rank_estimate"), rank::estimate);
    same("kinds", &golden("kinds"), kinds::kinds);
    same(
        "stats deletions",
        &golden::<DeletionsDoc>("stats.deletions"),
        page,
    );
    same(
        "stats overlap",
        &golden::<OverlapDoc>("stats.overlap"),
        page,
    );
    same("stats relay", &golden("stats.relay"), stats::relay);
    same("stats", &golden("stats"), stats::index);
    same(
        "stats summary",
        &golden::<StatsSummaryDoc>("stats.summary"),
        page,
    );
    same(
        "stats arrival-spread",
        &golden::<ArrivalSpreadDoc>("stats.arrival_spread"),
        page,
    );
    same(
        "stats spot-checks",
        &golden::<SpotChecksDoc>("stats.spot_checks"),
        page,
    );
    same(
        "stats deletion-compliance",
        &golden::<DeletionComplianceDoc>("stats.deletion_compliance"),
        page,
    );
    same(
        "stats no-holder-left",
        &golden::<NoHolderLeftDoc>("stats.no_holder_left"),
        page,
    );
    same(
        "stats selective-absence",
        &golden::<SelectiveAbsenceDoc>("stats.selective_absence"),
        page,
    );
    same(
        "stats relay-reach",
        &golden::<RelayReachDoc>("stats.relay_reach"),
        page,
    );
    same(
        "stats relay-census",
        &golden::<RelayCensusDoc>("stats.relay_census"),
        page,
    );
    same(
        "stats one-group",
        &golden::<OneGroupDoc>("stats.one_group"),
        page,
    );
    same("stats zaps", &golden::<ZapsDoc>("stats.zaps"), page);
}

/// How far back history is on a relay whose oldest event is of 2021-03.
fn reach(state: &str, t_from: u64) -> Value {
    json!({ "state": state, "state_ms": 1_796_812_930_000_i64, "t_from": t_from, "uncovered_s": 0,
            "oldest_event": 1_614_556_800 })
}

fn by_relay() -> CoverageDoc {
    changed("coverage", |doc| {
        let window = |from: u64, to: u64, status: &str| json!({ "t_from": from, "t_to": to, "status": status });
        let of = |relay: &str,
                  method: &str,
                  history: Value,
                  share: Value,
                  refused: u64,
                  windows: Value| {
            json!({ "relay": relay, "history": history, "covered_of_asked": share,
                    "windows": windows, "refused": refused,
                    "methods": [{ "method": method, "covered_of_asked": share, "windows": windows, "refused": refused }] })
        };
        let windows = json!([
            window(1_704_067_200, 1_796_083_200, "ok"),
            window(1_688_169_600, 1_704_067_200, "interrupted"),
        ]);
        let long = format!("wss://{}.example", "a".repeat(200));
        let mut nothing = reach("refused_auth", 0);
        for key in ["t_from", "uncovered_s", "oldest_event"] {
            nothing[key] = Value::Null;
        }
        let asking = reach("asking", 1_688_169_600);
        doc["items"] = json!([
            of(
                "wss://relay.nostr.bg",
                "req",
                asking,
                0.846_581.into(),
                0,
                windows
            ),
            of(&long, "neg", nothing, Value::Null, 3, json!([])),
        ]);
    })
}

/// One relay, which one method read whole and the other one not at all.
fn of_one_relay() -> CoverageDoc {
    changed("coverage", |doc| {
        let window = |status: &str| json!([{ "t_from": 1_704_067_200, "t_to": 1_796_860_800, "status": status }]);
        doc["items"] = json!([{
            "relay": "wss://relay.nostr.bg", "history": reach("done", 0), "covered_of_asked": 1.0, "windows": window("ok"), "refused": 4,
            "methods": [
                { "method": "neg", "covered_of_asked": 0.0, "windows": window("refused"), "refused": 4 },
                { "method": "req", "covered_of_asked": 1.0, "windows": window("ok"), "refused": 0 },
            ],
        }]);
    })
}

// Property (`render::v010_words`): the author text keeps its measured counts whatever the state of the ranking, says that
// only the stored lists count, and has the words of the state in place of a rank; a count that is not known is on the
// line of its word and is no 0. Source of truth: the sentences of docs/spec/web.md#states, and the document.
#[test]
fn v010_words() {
    let shown = |state: &str| {
        let doc: AuthorDoc = changed("author", |doc| {
            (doc["rank"], doc["rank_state"]) = (Value::Null, state.into());
            doc["counts"]["muted_by"] = Value::Null;
            doc["missing"]["counts.muted_by"] = "not_collected".into();
        });
        of_author(&doc, &TTY)
    };
    for (state, words) in [
        (
            "no_seeds",
            "no ranking: set [rank] seeds, for example your own key",
        ),
        ("no_converged_run", "no converged run yet"),
        (
            "failed",
            "no ranking: the count of it failed, and it is tried again",
        ),
        (
            "over_memory_bound",
            "the follow graph is over the memory bound",
        ),
        (
            "computed_anew",
            "computed anew, back some minutes after the statistics are complete",
        ),
        ("not_in_graph", "not in the follow graph"),
    ] {
        let text = shown(state);
        assert!(text.contains(&format!("rank       {words}\n")), "{text}");
        for part in [
            "1,873 followers",
            "1,203 notes, 101 of them replies",
            "41 gained · 9 lost since 2026-11-09",
            "only the kind 3 versions this installation stored count",
            "counts.muted by: not collected",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(
            !text.contains("mutes") && !text.contains("of 100"),
            "{text}"
        );
    }
    let text = of_author(&golden("author"), &TTY);
    for part in [
        "25 of 100 · position 20,518",
        "point of view of 10 seeds",
        "run 412 of insert day 2026-12-09",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

/// The events of a month against the month before, which fewer relays covered and which has none of kind 1059.
fn compared(of_month: &StatsEventsDoc) -> StatsEventsDoc {
    let mut doc = serde_json::to_value(of_month).unwrap();
    doc["params"]["compare"] = "previous".into();
    let october = json!({ "start": "2026-10-01", "events": 13_657_806, "received_bytes": 3_990_204_118_u64,
                          "disk_bytes": 6_010_377_204_u64 });
    let against = [(october, json!(0.04)), (Value::Null, Value::Null)];
    let items = doc["items"].as_array_mut().unwrap().iter_mut();
    for (item, (then, change)) in items.zip(against) {
        (item["compared"], item["change"]) = (then, change);
        item["coverage_changed"] = true.into();
    }
    let mut october = doc["coverage"][0].clone();
    (october["month"], october["relays_covered"]) = ("2026-10".into(), 1_003.into());
    (october["weighted_share"], october["low_coverage"]) = (0.71.into(), true.into());
    doc["coverage"].as_array_mut().unwrap().insert(0, october);
    let cite = doc["cite"].as_str().unwrap();
    doc["cite"] = cite
        .replace("period month ·", "period month, compare previous ·")
        .replace("--month 2026-11", "--month 2026-11 --compare previous")
        .into();
    serde_json::from_value(doc).unwrap()
}

// Property: with `compare` a row ends with the signed change, the other period and the value there of the number that
// stands for the question, short from a million on, and the months whose change can be the collector's are named once, or
// the day or the kind when the others of its month are alike; a line fits its terminal. In a pipe the four are columns of
// their own, and a period with no other item has dashes. Source of truth: the value given to each document, and
// docs/spec/cli.md#stats.
#[test]
fn change_beside_its_number() {
    fn shown<D: Paged + DeserializeOwned>(name: &str, then: Value, want: [&str; 2]) {
        let with = |then: &Value, change: Value| -> D {
            changed(name, |doc| {
                doc["params"]["compare"] = "previous".into();
                for item in doc["items"].as_array_mut().unwrap() {
                    (item["compared"], item["change"]) = (then.clone(), change.clone());
                    item["coverage_changed"] = true.into();
                }
            })
        };
        let doc = with(&then, json!(-0.125));
        let text = page(&doc, &TTY);
        assert!(
            text.contains(&format!("  -12.5 % on {}\n", want[0])),
            "{text}"
        );
        for most in [80, 100, 120] {
            let text = page(&doc, &Style { width: most, ..TTY });
            assert!(text.lines().all(|line| width(line) <= most), "{text}");
        }
        assert_eq!(text.matches("can be that").count(), 1, "{text}");
        let piped = page(&doc, &PIPE);
        let end = format!("\t-0.125\t{}\ttrue", want[1]);
        assert!(piped.lines().all(|row| row.ends_with(&end)), "{piped}");
        let none = page(&with(&Value::Null, Value::Null), &PIPE);
        assert!(
            none.lines().all(|row| row.ends_with("\t—\t—\t—\ttrue")),
            "{none}"
        );
    }
    let start = |start: &str| json!({ "start": start, "events": 1_000, "received_bytes": 1 });
    let want = ["2026-11-27 (1,000)", "2026-11-27\t1000"];
    shown::<StatsEventsDoc>("stats.events", start("2026-11-27"), want);
    let then = json!({ "start": "2026-10-01", "authors": 1_200_000, "two_days": null });
    let want = ["2026-10 (1.2 M)", "2026-10\t1200000"];
    shown::<AuthorsDoc>("stats.authors", then, want);
    let then = |name: &str, field: &str, value: Value| {
        let doc: Value = golden(name);
        let mut then = doc["items"][0].clone();
        (then["month"], then[field]) = ("2026-10".into(), value);
        then
    };
    let then_of = then("stats.replication", "one_relay_share", json!(0.16));
    let want = ["2026-10 (16.0 %)", "2026-10\t0.16"];
    shown::<ReplicationDoc>("stats.replication", then_of, want);
    let want = ["2026-10 (56.0 M)", "2026-10\t56000000"];
    let authors = then("stats.author_volume", "authors", 56_000_000.into());
    shown::<AuthorVolumeDoc>("stats.author_volume", authors, want);
    let requests = then("stats.deletions", "requests", 56_000_000.into());
    shown::<DeletionsDoc>("stats.deletions", requests, want);

    // the coverage of the months of three days is another for the first one alone, and its number was 1
    let doc: StatsEventsDoc = changed("stats.events", |doc| {
        doc["params"]["compare"] = "previous".into();
        for (n, item) in (0..).zip(doc["items"].as_array_mut().unwrap()) {
            (item["compared"], item["change"]) = (start("2026-11-27"), json!(502_117.0));
            item["coverage_changed"] = (n == 0).into();
        }
    });
    let text = page(&doc, &TTY);
    assert!(text.contains("  +50,211,700 % on "), "{text}");
    assert!(
        text.contains("\nchange     2026-11-28: the coverage"),
        "{text}"
    );
    let doc: ReplicationDoc = changed("stats.replication", |doc| {
        doc["params"]["compare"] = "previous".into();
        let mut item = doc["items"][0].clone();
        (item["compared"], item["change"]) = (Value::Null, Value::Null);
        item["coverage_changed"] = false.into();
        let mut other = item.clone();
        (other["kind"], other["coverage_changed"]) = (7.into(), true.into());
        doc["items"] = json!([item, other]);
    });
    let text = page(&doc, &TTY);
    assert!(
        text.contains("\nchange     2026-11 kind 7: the coverage"),
        "{text}"
    );
}

/// The document `name` for a request that has `kinds` beside those of its rows: these are stored at `skip`, and those of
/// `left_out` are never counted by the question.
fn with_kinds<D: Serialize + DeserializeOwned>(
    name: &str,
    kinds: &str,
    skipped: &[u16],
    left_out: &[u16],
) -> D {
    changed(name, |doc| {
        doc["skipped_kinds"] = json!(skipped);
        if !left_out.is_empty() {
            doc["left_out_kinds"] = json!(left_out);
        }
        let cite = doc["cite"].as_str().unwrap().replace("kinds 1", kinds);
        doc["cite"] = cite.into();
    })
}

/// The screens of the read commands, most of them from the documents of docs/spec/api.md.
pub(crate) fn references() -> Vec<Reference> {
    fn of<D: Paged + Serialize + DeserializeOwned + 'static>(
        name: &'static str,
        typed: &str,
        document: &str,
    ) -> Reference {
        Reference::new(
            name,
            format!("bigbrotr {typed}"),
            &golden::<D>(document),
            page::<D>,
        )
    }
    let doc: AuthorDoc = golden("author");
    let npub = of_author(&doc, &PIPE);
    let npub = npub.lines().next().unwrap();
    let npub = npub.strip_prefix("npub\t").unwrap().to_owned();
    let author = "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1";
    let query = format!("bigbrotr query --authors {author} --limit 3");
    let relays = format!("{query} --with relays");
    let month = "bigbrotr coverage --by month --month 2026-11";
    // the first closed day has an answer to each question, and no number of a period that ended
    let first: StatsIndexDoc = changed("stats", |doc| {
        let mut missing = json!({});
        for item in doc["items"].as_array_mut().unwrap() {
            if !item["now"].is_null() {
                let question = item["question"].as_str().unwrap();
                missing[format!("{question}.now")] = "not_yet".into();
            }
            (item["available"], item["now"], item["links"]["now"]) =
                (true.into(), Value::Null, Value::Null);
            item["complete_to"] = "2026-11-14".into();
        }
        let items = doc["items"].as_array_mut().unwrap();
        let mut spread = items[0].clone();
        (spread["question"], spread["asks"]) = (
            "arrival-spread".into(),
            "How fast does an event spread to other relays?".into(),
        );
        (spread["available"], spread["first_day"]) = (false.into(), "2026-11-22".into());
        items.push(spread);
        missing["arrival-spread"] = "not_yet".into();
        doc["missing"] = missing;
    });
    // 11 h 20 min before the first count
    let count = FirstCount {
        period: Period::Day,
        at_ms: Some(1_794_789_000_000),
        in_s: 40_800,
        meanwhile: "bigbrotr query '{}' --count --by kind".into(),
        failed: None,
        missing: Missing::default(),
    };
    let no_rank = ReadError::RankUnavailable {
        last: None,
        over: None,
        first: Some(Box::new(count.clone())),
        failed: None,
    };
    let no_rank = no_rank.problem().detail;
    let index: StatsIndexDoc = golden("stats");
    let none: StatsIndexDoc = changed("stats", |doc| {
        let mut missing = json!({});
        for item in doc["items"].as_array_mut().unwrap() {
            (item["available"], item["now"]) = (false.into(), Value::Null);
            item["complete_to"] = Value::Null;
            missing[item["question"].as_str().unwrap()] = "not_yet".into();
        }
        doc["missing"] = missing;
        doc["first_count"] = json!(count);
    });
    let uncovered: CoverageDoc = changed("coverage", |doc| {
        (doc["items"], doc["complete_to"]) = (json!([]), Value::Null);
        doc["first_count"] = json!(count);
    });
    // twelve months, the fourth and the last of them with few of the relays
    let recent: StatsEventsDoc = changed("stats.events", |doc| {
        let month = |m: u32| format!("2026-{m:02}");
        let covered = |m: u32| if m == 4 || m == 12 { 703 } else { 1_290 + m };
        doc["items"] = (1..=12)
            .map(|m| {
                let events = 41_204_118 + 1_350_207 * u64::from(m);
                let events = if m == 12 { events / 4 } else { events };
                json!({
                    "start": format!("{}-01", month(m)), "events": events,
                    "received_bytes": events * 281, "disk_bytes": events * 187
                })
            })
            .collect();
        doc["coverage"] = (1..=12)
            .map(|m| {
                json!({
                    "month": month(m), "relays_covered": covered(m), "relays_collected": 1_482,
                    "weighted_share": if covered(m) == 703 { 0.71 } else { 0.91 },
                    "low_coverage": covered(m) == 703
                })
            })
            .collect();
        doc["params"] = json!({ "by": "all", "period": "month" });
        doc["range"] = json!({
            "since": "2026-01", "until": "2026-12",
            "wider": "bigbrotr stats events --period month --since all --by all --as-of 2026-12-09"
        });
    });
    let ranked: StatsEventsDoc = changed("stats.events", |doc| {
        doc["items"] = [
            ("note", 30_118_204_u64),
            ("reaction", 14_004_118),
            ("message", 8_204_377),
            ("list", 1_204_004),
            ("payment", 310_022),
        ]
        .into_iter()
        .map(|(family, events)| {
            json!({
                "start": "2026-11-01", "family": family, "events": events,
                "received_bytes": events * 281, "disk_bytes": events * 187
            })
        })
        .collect();
        doc["params"] = json!({ "by": "family", "period": "month" });
        doc["range"] = json!({ "since": "2026-11", "until": "2026-11", "wider": null });
    });
    let one_time: AuthorDoc = changed("author", |doc| {
        for key in [
            "counts",
            "profile",
            "events",
            "marked",
            "kinds",
            "months",
            "follows",
            "relay_list",
            "found_on",
            "relays_per_event",
        ] {
            doc[key] = Value::Null;
        }
        doc["deletions"] = json!({ "requests": 0, "items": [] });
        (doc["rank"], doc["rank_state"]) = (Value::Null, "not_in_graph".into());
        (doc["follows_change"], doc["one_time_key"]) = (Value::Null, true.into());
        let unknown = "not_measured";
        doc["missing"] = json!({
            "found_on": unknown, "counts": unknown, "follows_change": unknown, "relays_per_event": unknown,
        });
    });
    // the budget ended after one event
    let mut short = events_page();
    short.items.as_mut().unwrap().truncate(1);
    short.read_to = Some(1_810_200_000);
    let mut skipped = events_page();
    (skipped.items, skipped.page.next, skipped.skipped_kinds) = (None, None, vec![1059, 1060]);
    let mut untagged = events_page();
    untagged.untagged_kinds = vec![KindRange::One(7), KindRange::Range([30_000, 30_099])];
    let rebuilding: ReplicationDoc = changed("stats.replication", |doc| {
        doc["rebuilding"] =
            json!({ "since_ms": 1_796_812_937_104_i64, "good_as_of": "2026-12-08" });
        doc["not_recorded"] = json!(["2026-09"]);
        let note = "computed on 2026-12-01, before the removal of its source";
        doc["kept"] = json!([{ "month": "2026-10", "as_of": "2026-12-01", "note": note }]);
        doc["next"] = "eyJrIjpbMjAyNjExLDFdfQ".into();
    });
    let failure = |table: &str, waits_for: Value| {
        json!({
            "table": table, "waits_for": waits_for, "why": "memory",
            "reason": "there was not enough memory for it", "months": [], "since_ms": 1_796_785_200_000_i64,
            "tries": 3, "tried_ms": 1_796_792_820_000_i64, "next_ms": 1_796_796_420_000_i64
        })
    };
    let rank_failed: RankDoc = changed("rank", |doc| {
        doc["failed"] = failure("rank", Value::Null);
    });
    let failed: ReplicationDoc = changed("stats.replication", |doc| {
        doc["failed"] = failure("replication_month", "overlap".into());
    });
    let none_failed = FirstCount {
        failed: serde_json::from_value(failure("kind_day", Value::Null)).unwrap(),
        at_ms: Some(1_796_796_420_000),
        in_s: 1_020,
        ..count.clone()
    };
    let none_failed = StatsIndexDoc {
        first_count: Some(none_failed),
        ..none.clone()
    };
    let in_doubt = FirstCount {
        missing: Missing(vec![("failed".to_owned(), MissingWord::NotRead)]),
        at_ms: None,
        in_s: 300,
        ..count.clone()
    };
    let in_doubt = StatsIndexDoc {
        first_count: Some(in_doubt),
        ..none.clone()
    };
    let of_month: StatsEventsDoc = changed("stats.events", |doc| {
        doc["params"]["period"] = "month".into();
        let item = |kind: u16, name: &str, family: &str, n: u64, bytes: [u64; 2]| {
            json!({ "start": "2026-11-01", "kind": kind, "name": name, "nip": null, "family": family, "events": n,
                    "received_bytes": bytes[0], "disk_bytes": bytes[1] })
        };
        doc["items"] = json!([
            item(
                1,
                "short text note",
                "note",
                14_204_118,
                [4_120_511_204, 6_204_118_377]
            ),
            item(
                1059,
                "gift wrap",
                "message",
                2_104_377,
                [1_660_204_118, 412_004_118]
            ),
        ]);
        let cite = doc["cite"].as_str().unwrap();
        doc["cite"] = cite
            .replace(
                "events 2026-11-28..2026-11-30, kinds 1",
                "events 2026-11, period month",
            )
            .replace(
                "--period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
                "--period month --month 2026-11",
            )
            .into();
    });
    let compared = compared(&of_month);
    let not_stored: OverlapDoc = changed("stats.overlap", |doc| {
        (doc["items"], doc["next"]) = (json!([]), Value::Null);
        doc["not_stored"] = json!([{ "month": "2026-11", "recipe": 13 }]);
    });
    let from = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    let no_seeds: AuthorDoc = changed("author", |doc| {
        (doc["rank"], doc["rank_state"]) = (Value::Null, "no_seeds".into());
    });
    let one_spread: ArrivalSpreadDoc = changed("stats.arrival_spread", |doc| {
        doc["not_recorded"] = json!([]);
        let items = doc["items"].as_array_mut().unwrap();
        items.retain(|item| item["k_band"] == 50);
        let cite = doc["cite"].as_str().unwrap();
        let cite = cite.replace("--since 2026-10 --until 2026-11", "--month 2026-11");
        doc["cite"] = cite.replace("2026-10..2026-11", "2026-11").into();
    });
    let every_relay: RelayCensusDoc = changed("stats.relay_census", |doc| {
        doc["params"]["by"] = "all".into();
        let items = doc["items"].as_array_mut().unwrap();
        items.dedup_by_key(|item| item["day"].clone());
        for item in items {
            item["value"] = Value::Null;
            (item["relays"], item["share"]) = (item["counted"].clone(), json!(1.0));
        }
        let cite = doc["cite"]
            .as_str()
            .unwrap()
            .replace("by software", "by all");
        doc["cite"] = cite.replace(" --by software", "").into();
    });
    let one_country: OneGroupDoc = changed("stats.one_group", |doc| {
        doc["not_recorded"] = json!([]);
        doc["params"]["by"] = "country".into();
        let items = doc["items"].as_array_mut().unwrap();
        items.retain(|item| item["month"] == "2026-11" && item["by"] == "country");
        let mut unknown = items[0].clone();
        items[0]["name"] = "US".into();
        items[0]["not_known"] = 0.into();
        unknown["name"] = "wss://relay.example.com".into();
        for field in ["events", "notes", "on_one_relay", "not_known"] {
            unknown[field] = 3.into();
        }
        unknown["share"] = json!(0.0000024);
        items.push(unknown);
        let cite = doc["cite"].as_str().unwrap();
        let cite = cite.replace(
            "--since 2026-10 --until 2026-11",
            "--month 2026-11 --by country",
        );
        doc["cite"] = cite
            .replace("2026-10..2026-11", "2026-11, by country")
            .into();
    });
    let asked = "kinds 1,445,20001";
    let events: StatsEventsDoc = with_kinds("stats.events", "kinds 1,20001", &[20_001], &[]);
    let replication: ReplicationDoc = with_kinds("stats.replication", asked, &[20_001], &[445]);
    let volume: AuthorVolumeDoc = with_kinds("stats.author_volume", asked, &[20_001], &[445]);
    let delay: StatsDelayDoc = with_kinds("stats.delay", "kinds 1,20001", &[20_001], &[]);
    // live began on 20 November, and a note is dated in a month that has not begun
    let in_part: StatsDelayDoc = changed("stats.delay", |doc| {
        doc["range"]["until"] = "2027-01".into();
        let items = doc["items"].as_array_mut().unwrap();
        (items[0]["p50_s"], items[0]["p95_s"]) = (Value::Null, Value::Null);
        items[0]["live_from"] = "2026-11-20".into();
        let mut ahead = items[0].clone();
        (ahead["month"], ahead["live_from"]) = ("2027-01".into(), Value::Null);
        (ahead["events"], ahead["events_live"]) = (1.into(), 1.into());
        ahead["buckets"] = json!([{ "from_s": null, "to_s": 0, "late": "no", "events": 1 }]);
        items.push(ahead);
        let cite = doc["cite"].as_str().unwrap();
        let cite = cite.replace("--month 2026-11", "--since 2026-11 --until 2027-01");
        doc["cite"] = cite
            .replace("delay 2026-11", "delay 2026-11..2027-01")
            .into();
    });
    let vanish: DeletionsDoc = changed("stats.deletions", |doc| {
        doc["skipped_kinds"] = json!([62]);
        let items = doc["items"].as_array_mut().unwrap();
        items.retain(|item| item["kind"] == 5);
        doc["targets"]["vanish"] = 0.into();
        doc["marked"]["vanish_requested"] = 0.into();
    });
    // an installation that runs no census
    let no_census: RelayReachDoc = changed("stats.relay_reach", |doc| {
        (doc["items"], doc["next"]) = (Value::Null, Value::Null);
        doc["missing"] = json!({ "items": "not_measured" });
    });
    vec![
        Reference::new("rank/rank", "bigbrotr rank", &golden("rank"), of_rank),
        Reference::new("rank/failed", "bigbrotr rank", &rank_failed, of_rank),
        Reference::new(
            "rank/from",
            format!("bigbrotr rank --from {from}"),
            &golden::<RankEstimateDoc>("rank_estimate"),
            rank::estimate,
        ),
        Reference::new(
            "author/no-seeds",
            format!("bigbrotr author {npub}"),
            &no_seeds,
            of_author,
        ),
        Reference::new(
            "stats/rebuilding",
            "bigbrotr stats replication --since 2026-09 --until 2026-11",
            &rebuilding,
            page,
        ),
        Reference::new("stats/failed", "bigbrotr stats replication", &failed, page),
        Reference::new(
            "stats/events-left-out",
            "bigbrotr stats events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1,20001",
            &events,
            page,
        ),
        Reference::new(
            "stats/replication-left-out",
            "bigbrotr stats replication --month 2026-11 --kinds 1,445,20001",
            &replication,
            page,
        ),
        Reference::new(
            "stats/author-volume-left-out",
            "bigbrotr stats author-volume --month 2026-11 --kinds 1,445,20001",
            &volume,
            page,
        ),
        Reference::new(
            "stats/delay-left-out",
            "bigbrotr stats delay --month 2026-11 --kinds 1,20001",
            &delay,
            page,
        ),
        Reference::new(
            "stats/delay-in-part",
            "bigbrotr stats delay --since 2026-11 --until 2027-01 --kinds 1",
            &in_part,
            page,
        ),
        Reference::new(
            "stats/deletions-left-out",
            "bigbrotr stats deletions --month 2026-11",
            &vanish,
            page,
        ),
        Reference::new(
            "stats/events-month",
            "bigbrotr stats events --period month --month 2026-11",
            &of_month,
            page,
        ),
        Reference::new(
            "stats/compare",
            "bigbrotr stats events --period month --month 2026-11 --compare previous",
            &compared,
            page,
        ),
        Reference::new(
            "stats/not-stored",
            "bigbrotr stats overlap --month 2026-11 --relay wss://relay.example.org",
            &not_stored,
            page,
        ),
        Reference::new(
            "author/author",
            format!("bigbrotr author {npub}"),
            &doc,
            of_author,
        ),
        Reference::new("query/events", query.clone(), &events_page(), of_events),
        Reference::new("query/relays", relays, &events_with_relays(), of_events),
        Reference::new(
            "author/one-time-key",
            format!("bigbrotr author {npub}"),
            &one_time,
            of_author,
        ),
        Reference::new(
            "query/arrival",
            format!("{query} --sort arrived_ms"),
            &page_by_arrival(),
            of_events,
        ),
        Reference::new("query/short", query, &short, of_events),
        Reference::new(
            "query/skipped",
            "bigbrotr query --kinds 1059,1060",
            &skipped,
            of_events,
        ),
        Reference::new(
            "query/untagged",
            "bigbrotr query '{\"#t\":[\"relay\"]}' --limit 3",
            &untagged,
            of_events,
        ),
        Reference::new(
            "coverage/month",
            month,
            &golden::<CoverageDoc>("coverage"),
            of_coverage,
        ),
        Reference::new(
            "coverage/month-detail",
            format!("{month} -v"),
            &golden::<CoverageDoc>("coverage"),
            of_coverage,
        ),
        Reference::new(
            "coverage/first-day",
            "bigbrotr coverage --by month",
            &uncovered,
            of_coverage,
        ),
        Reference::new(
            "coverage/relay",
            "bigbrotr coverage",
            &by_relay(),
            of_coverage,
        ),
        Reference::new(
            "coverage/one",
            "bigbrotr coverage --relay wss://relay.nostr.bg",
            &of_one_relay(),
            of_coverage,
        ),
        Reference::new(
            "kinds/kinds",
            "bigbrotr kinds --kinds 1,1059,30023",
            &golden::<KindsDoc>("kinds"),
            kinds::kinds,
        ),
        Reference::new("stats/stats", "bigbrotr stats", &index, stats::index),
        Reference::new(
            "stats/stats-detail",
            "bigbrotr stats -v",
            &index,
            stats::index,
        ),
        Reference::new("stats/first", "bigbrotr stats", &first, stats::index),
        Reference::new("stats/first-day", "bigbrotr stats", &none, stats::index),
        Reference::new(
            "stats/first-day-failed",
            "bigbrotr stats",
            &none_failed,
            stats::index,
        ),
        Reference::new(
            "stats/first-day-in-doubt",
            "bigbrotr stats",
            &in_doubt,
            stats::index,
        ),
        Reference::fixed(
            "stats/question-first-day",
            "bigbrotr stats events",
            move |style| stats::first_day(&count, style),
        ),
        Reference::fixed("rank/first-day", "bigbrotr rank", move |_| {
            rank::first_day(&no_rank)
        }),
        Reference::new(
            "stats/events-recent",
            "bigbrotr stats events --period month --by all",
            &recent,
            page::<StatsEventsDoc>,
        ),
        Reference::new(
            "stats/events-ranked",
            "bigbrotr stats events --period month --month 2026-11 --by family --sort events",
            &ranked,
            page::<StatsEventsDoc>,
        ),
        of::<StatsEventsDoc>(
            "stats/events-detail",
            "stats events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1 -v",
            "stats.events",
        ),
        of::<StatsEventsDoc>(
            "stats/events-cite",
            "stats events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1 --cite",
            "stats.events",
        ),
        of::<StatsEventsDoc>(
            "stats/events",
            "stats events --period day --since 2026-11-28 --until 2026-11-30 --kinds 1",
            "stats.events",
        ),
        of::<ReplicationDoc>(
            "stats/replication",
            "stats replication --month 2026-11 --kinds 1",
            "stats.replication",
        ),
        of::<AuthorsDoc>(
            "stats/authors",
            "stats authors --period month --since 2026-10 --until 2026-11",
            "stats.authors",
        ),
        of::<AuthorVolumeDoc>(
            "stats/author-volume",
            "stats author-volume --month 2026-11 --kinds 1",
            "stats.author_volume",
        ),
        of::<CitedDoc>("stats/cited", "stats cited", "stats.cited"),
        of::<StatsDelayDoc>(
            "stats/delay",
            "stats delay --month 2026-11 --kinds 1",
            "stats.delay",
        ),
        of::<DeletionsDoc>(
            "stats/deletions",
            "stats deletions --month 2026-11",
            "stats.deletions",
        ),
        of::<OverlapDoc>(
            "stats/overlap",
            "stats overlap --month 2026-11",
            "stats.overlap",
        ),
        Reference::new(
            "stats/relay",
            "bigbrotr stats relay wss://relay.example.com --since 2026-10 --until 2026-11",
            &golden::<StatsRelayDoc>("stats.relay"),
            stats::relay,
        ),
        of::<StatsSummaryDoc>(
            "stats/summary",
            "stats summary --name events_total,events_month,one_relay_share",
            "stats.summary",
        ),
        of::<ArrivalSpreadDoc>(
            "stats/arrival-spread",
            "stats arrival-spread --since 2026-10 --until 2026-11 --kinds 1",
            "stats.arrival_spread",
        ),
        Reference::new(
            "stats/arrival-spread-first",
            "bigbrotr stats arrival-spread",
            &first_spread(),
            page,
        ),
        Reference::new(
            "stats/arrival-spread-one",
            "bigbrotr stats arrival-spread --month 2026-11 --kinds 1",
            &one_spread,
            page,
        ),
        of::<SpotChecksDoc>(
            "stats/spot-checks",
            "stats spot-checks --month 2026-11",
            "stats.spot_checks",
        ),
        of::<DeletionComplianceDoc>(
            "stats/deletion-compliance",
            "stats deletion-compliance --month 2026-11",
            "stats.deletion_compliance",
        ),
        of::<NoHolderLeftDoc>(
            "stats/no-holder-left",
            "stats no-holder-left --since 2026-09 --until 2026-11",
            "stats.no_holder_left",
        ),
        of::<SelectiveAbsenceDoc>(
            "stats/selective-absence",
            "stats selective-absence --month 2026-11",
            "stats.selective_absence",
        ),
        of::<RelayReachDoc>(
            "stats/relay-reach",
            "stats relay-reach --network clearnet",
            "stats.relay_reach",
        ),
        of::<RelayCensusDoc>(
            "stats/relay-census",
            "stats relay-census --since 2026-12-08 --until 2026-12-09 --by software",
            "stats.relay_census",
        ),
        Reference::new(
            "stats/relay-census-all",
            "bigbrotr stats relay-census --since 2026-12-08",
            &every_relay,
            page,
        ),
        of::<OneGroupDoc>(
            "stats/one-group",
            "stats one-group --since 2026-10 --until 2026-11",
            "stats.one_group",
        ),
        Reference::new(
            "stats/one-group-country",
            "bigbrotr stats one-group --month 2026-11 --by country",
            &one_country,
            page,
        ),
        Reference::new(
            "stats/reach-not-measured",
            "bigbrotr stats relay-reach --network clearnet",
            &no_census,
            page,
        ),
        Reference::new(
            "stats/zaps",
            "bigbrotr stats zaps --since 2026-09",
            &zaps_by_month(),
            page,
        ),
        of::<ZapsDoc>(
            "stats/zaps-receivers",
            "stats zaps --month 2026-11 --target-type p",
            "stats.zaps",
        ),
    ]
}

/// `events_page` of `--with relays`: seen on two relays, on none that is known, and on none.
fn events_with_relays() -> EventsDoc {
    let mut doc = serde_json::to_value(events_page()).unwrap();
    let seen = |relay: &str| json!({ "relay": relay, "first_seen_ms": 1_810_285_102_250_i64, "method": "live" });
    let items = doc["items"].as_array_mut().unwrap();
    items[0]["relays"] = json!([
        seen("wss://relay.damus.io"),
        seen("wss://relay.example.net")
    ]);
    items[1]["relays"] = Value::Null;
    items[2]["relays"] = json!([]);
    doc["missing"] = json!({ "items.relays": "not_recorded" });
    serde_json::from_value(doc).unwrap()
}

// Property: a terminal says under the rows where a list by `created_at` began; under one by arrival, which has another
// order, and which can have an `until` too, it says no such thing. Source of truth: docs/spec/cli.md#author-coverage-query,
// docs/spec/api.md#arrival.
#[test]
fn only_the_newest_first_begin_at_an_end() {
    let mut doc = events_page();
    let line = "newest first, from 2027-05-14 09:15:59 UTC back";
    assert!(of_events(&doc, &TTY).contains(line));
    for item in doc.items.iter_mut().flatten() {
        item.arrived_ms = Some(1_810_285_102_250);
    }
    let by_arrival = of_events(&doc, &TTY);
    assert!(!by_arrival.contains("newest first"), "{by_arrival}");
}

// Property: a row has the cells of the group that `by` asks for: a kind with its name, a NIP, a family or none; a word
// that the registry does not have is a dash; a pipe has the cells bare. Source of truth: the document written here by
// hand, and docs/spec/api.md#res-stats, "The key of an item".
#[test]
fn a_row_has_the_cells_of_its_group() {
    let rows = |by: &str, keys: Value| {
        let doc: StatsEventsDoc = changed("stats.events", |doc| {
            doc["params"]["by"] = by.into();
            let mut item =
                json!({ "start": "2026-11-28", "events": 1_500, "received_bytes": 2_000 });
            let of = item.as_object_mut().unwrap();
            of.extend(keys.as_object().unwrap().clone());
            doc["items"] = json!([item]);
        });
        let text = page(&doc, &TTY);
        let header = text.lines().find(|l| l.starts_with("DAY")).unwrap();
        let words: Vec<String> = header.split_whitespace().map(str::to_owned).collect();
        (words.join(" "), page(&doc, &PIPE))
    };
    let unknown = json!({ "kind": 65_000, "name": null, "nip": null, "family": "other" });
    for (by, keys, header, cells) in [
        (
            "kind",
            unknown,
            "DAY KIND NAME EVENTS RECEIVED",
            "\t65000\t—",
        ),
        (
            "nip",
            json!({ "nip": "25" }),
            "DAY NIP EVENTS RECEIVED",
            "\t25",
        ),
        (
            "nip",
            json!({ "nip": null }),
            "DAY NIP EVENTS RECEIVED",
            "\t—",
        ),
        (
            "family",
            json!({ "family": "note" }),
            "DAY FAMILY EVENTS RECEIVED",
            "\tnote",
        ),
        ("all", json!({}), "DAY EVENTS RECEIVED", ""),
    ] {
        let want = (
            header.to_owned(),
            format!("2026-11-28{cells}\t1500\t2000\n"),
        );
        assert_eq!(rows(by, keys), want, "{by}");
    }
}

// Property: the two shares of a spot check stand apart, each with what it is of; one of too few answers says how many it
// needs, on a terminal and in a pipe, and is never a 0, nor is the zero that was measured called too few. Source of
// truth: the documents written here by hand, and docs/spec/cli.md#stats.
#[test]
fn a_share_of_few_answers_says_so() {
    let text = |least: u64, announced: Value, absent: Value, style: &Style| {
        let doc: SpotChecksDoc = changed("stats.spot_checks", |doc| {
            doc["params"]["min_answers"] = least.into();
            doc["items"] = json!([{ "relay": "wss://a.example", "month": "2026-11",
                                    "announced": announced, "claimed_absent": absent }]);
        });
        page(&doc, style)
    };
    let counts = |served: u64, not_served: u64, name: &str, share: Value| {
        let mut counts = json!({ "served": served, "not_served": not_served, "not_checkable": 3 });
        counts[name] = share;
        counts
    };
    let few = counts(10, 9, "not_served_share", Value::Null);
    let none = counts(0, 40, "served_share", json!(0.0));
    let shown = text(20, few.clone(), none.clone(), &TTY);
    for line in [
        "announced: fewer than 20 answers: 10 served, 9 not served; 3 not checkable",
        "said to be absent: 0 of 40 served (0.0 %); 3 not checkable",
    ] {
        assert!(shown.contains(line), "{shown}");
    }
    assert_eq!(
        text(20, few, none.clone(), &PIPE),
        "2026-11\twss://a.example\t10\t9\t3\tfewer than 20 answers\t0\t40\t3\t0\n"
    );
    let nothing =
        json!({ "served": 0, "not_served": 0, "not_checkable": 3, "not_served_share": null });
    assert!(text(0, nothing, none, &TTY).contains("announced: no answer: 0 served, 0 not served"));
}

// Property: the other explanations of a missing event stand before the first number, on a terminal and among the lines
// of a pipe on stderr, whole; the authors stand under their relay and kind, and those that are left out are counted; a
// pipe names the list of each row. Source of truth:
// docs/spec/statistics.md#selective-absence and docs/spec/cli.md#stats.
#[test]
fn absence_is_no_verdict() {
    let doc: SelectiveAbsenceDoc = changed("stats.selective_absence", |doc| {
        doc["items"][0]["authors_standing_out"] = 1_005.into();
    });
    let explanations = serde_json::to_value(doc.explanations).unwrap();
    let explanations = explanations.as_array().unwrap();
    assert_eq!(explanations.len(), 3);
    let shown = page(&doc, &TTY);
    let first_number = shown.find("MONTH").unwrap();
    let before = shown[..first_number]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for explanation in explanations {
        assert!(before.contains(explanation.as_str().unwrap()), "{shown}");
    }
    assert!(shown.contains("more authors"), "{shown}");
    let notes = stats::notes(&doc, &PIPE);
    assert!(
        notes[0].starts_with("Other causes of a missing event\t"),
        "{notes:?}"
    );
    let pipe = page(&doc, &PIPE);
    let lists = pipe.lines().map(|line| line.split('\t').next().unwrap());
    let mut names: Vec<&str> = lists.collect();
    names.dedup();
    assert_eq!(names, ["relays", "authors"]);
}

// Property (`stats_words_v08`): no text of the questions on what relays give and keep has a word that claims more than
// they measure: on a terminal of 80 and of 200 columns, in a pipe, and in the lines of a pipe on stderr. Source of truth:
// the list of words of docs/spec/statistics.md#v08.
#[test]
fn stats_words_v08() {
    fn every_text<D: Paged + DeserializeOwned>(name: &str) -> String {
        let doc = golden::<D>(name);
        let wide = Style { width: 200, ..TTY };
        let notes = stats::notes(&doc, &PIPE).join("\n");
        [
            page(&doc, &TTY),
            page(&doc, &wide),
            page(&doc, &PIPE),
            notes,
        ]
        .join("\n")
    }
    let of_reach: RelayReachDoc = golden("stats.relay_reach");
    let texts = [
        every_text::<ArrivalSpreadDoc>("stats.arrival_spread"),
        every_text::<SpotChecksDoc>("stats.spot_checks"),
        every_text::<DeletionComplianceDoc>("stats.deletion_compliance"),
        every_text::<NoHolderLeftDoc>("stats.no_holder_left"),
        every_text::<SelectiveAbsenceDoc>("stats.selective_absence"),
        page(&of_reach, &TTY),
    ];
    for text in texts {
        for word in ["propagat", "censor", "evidence", "lost", "availab"] {
            assert!(!text.to_lowercase().contains(word), "{word}: {text}");
        }
    }
}

/// The receipts of three months whole: those of the first one, and a part of the second one, are stored without their tags.
fn zaps_by_month() -> ZapsDoc {
    changed("stats.zaps", |doc| {
        let class = |count: u64, msat: u64| json!({ "count": count, "msat": msat });
        let month = |month: &str, receipts: u64, msat: u64, unknown: u64| {
            json!({ "month": month, "target_type": null, "target": null, "receipts": receipts, "msat": msat,
                    "p50_msat": 100_000, "invalid": 3_402, "repeated": 1_204, "implausible": 18, "self": class(1_207, 96_500_100),
                    "receiver_signed": class(3_118, 402_330_000), "unknown": unknown, "missing": {} })
        };
        doc["items"] = json!([
            Zaps::not_measured("2026-09".into(), (None, None), 812),
            month("2026-10", 51_227, 14_123_858_000, 4_118),
            month("2026-11", 49_926, 14_778_495_021, 0),
        ]);
        doc["range"] = json!({ "since": "2026-09", "until": "2026-11", "wider": null });
        doc["cite"] = doc["cite"]
            .as_str()
            .unwrap()
            .replace("2026-11, target_type p", "2026-09..2026-11")
            .replace(
                "--month 2026-11 --target-type p",
                "--since 2026-09 --until 2026-11",
            )
            .into();
    })
}

// Property: the words before the first amount say that a receipt is a claim, and how much of the receipts the largest
// signers signed, on a terminal and on stderr in a pipe, and no share when there is none; no word says that a receipt is
// checked or paid. An amount is in sats on a terminal, to the last millisatoshi, and in a pipe the number of the document,
// whose unit stands on stderr. A month with no number has a dash in each column and no 0, and each month with receipts
// without their tags says how many. A pipe has the same columns whatever was asked. Source of truth: the document,
// 14,778,495,021 / 1,000 by hand, and docs/spec/statistics.md#zap-month.
#[test]
fn zap_words() {
    let doc = zaps_by_month();
    let shown = page(&doc, &TTY);
    let head = "Receipt amounts (unverified):\n- a receipt is a claim of its publisher: it proves no payment\n\
                - the 10 largest signers signed 87 % of all receipts that count in the period\n";
    assert!(shown.starts_with(head), "{shown}");
    assert!(shown.contains(" 14,778,495.021 "), "{shown}");
    assert!(shown.contains(" 14,123,858 "), "{shown}");
    let words: Vec<&str> = shown.split_whitespace().collect();
    let words = words.join(" ");
    let unknown = "unknown receipts stored without their tags: whom they name and what they state is not known \
                   2026-09: 812 2026-10: 4,118 complete";
    assert!(words.contains(unknown), "{shown}");
    assert!(words.contains(" 2026-09 — — — — — 2026-10 "), "{shown}");
    let piped = page(&doc, &PIPE);
    let row = "2026-11\t—\t—\t49926\t14778495021\t100000\t3402\t1204\t18\t1207\t96500100\t3118\t402330000\t0";
    assert_eq!(piped.lines().nth(2), Some(row));
    let none = format!("2026-09{}\t812", "\t—".repeat(12));
    assert_eq!(piped.lines().next(), Some(&*none));
    let of_targets = page(&golden::<ZapsDoc>("stats.zaps"), &PIPE);
    let columns = |text: &str| text.lines().next().unwrap().split('\t').count();
    assert_eq!(columns(&of_targets), columns(&piped));
    let notes = stats::notes(&doc, &PIPE).join("\n");
    assert!(
        notes.starts_with("Receipt amounts (unverified)\t"),
        "{notes}"
    );
    let unit = "amounts\tin millisatoshi, 1,000 to a sat";
    assert!(
        notes.contains(unit) && !shown.contains("millisat"),
        "{notes}"
    );
    for text in [&shown, &notes] {
        for word in ["volume", "zaps sent", "paid", "verified payment"] {
            assert!(!text.to_lowercase().contains(word), "{word}: {text}");
        }
    }

    // a page of `--all` that ends inside a month: the sentence and the month stand once under the whole list
    let part = |range: std::ops::Range<usize>, next: Option<&str>| -> ZapsDoc {
        let mut doc = serde_json::to_value(zaps_by_month()).unwrap();
        let key = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        let mut rows = doc["items"].as_array().unwrap().clone();
        for (at, of) in [(1, "p"), (2, "P")] {
            (rows[at]["target_type"], rows[at]["target"]) = (json!(of), json!(key));
        }
        (rows[2]["month"], rows[2]["unknown"]) = (json!("2026-10"), json!(4_118));
        rows[0]["target"] = json!(key);
        doc["items"] = rows[range].into();
        doc["links"]["self"] = "/v1/stats/zaps?target=npub1a&as_of=2026-12-09".into();
        doc["next"] = json!(next);
        serde_json::from_value(doc).unwrap()
    };
    let mut listing = Listing::default();
    (listing.all, listing.more) = (true, true);
    let pages = [part(0..2, Some("a")), part(2..3, None)];
    let first = stats::answer(&pages[0], &TTY, &mut listing);
    listing.more = false;
    let whole = first + &stats::answer(&pages[1], &TTY, &mut listing);
    for once in [
        "receipts stored without their tags",
        "2026-09: 812",
        "2026-10: 4,118",
    ] {
        assert_eq!(whole.matches(once).count(), 1, "{once}: {whole}");
    }
    // the key has one name, also in the month with no number
    assert_eq!(whole.matches("npub180c…h6w6").count(), 3, "{whole}");
    let alone = page(&part(0..1, None), &TTY);
    assert!(alone.contains("npub180c…h6w6"), "{alone}");

    let quiet: ZapsDoc = changed("stats.zaps", |doc| {
        doc["items"] = json!([]);
        doc["top10_signer_share"] = Value::Null;
    });
    let shown = page(&quiet, &TTY);
    assert!(!shown.contains('%') && shown.contains("no rows"), "{shown}");
}

// Property (`render::v010_words`): with no census the reach of the relays has no share and no 0: the text says that this
// installation does not measure it. Source of truth: docs/spec/web.md#states.
#[test]
fn reach_with_no_census() {
    let doc: RelayReachDoc = changed("stats.relay_reach", |doc| {
        (doc["items"], doc["missing"]) = (Value::Null, json!({ "items": "not_measured" }));
    });
    let shown = page(&doc, &TTY);
    let rows = shown.split("cite\n").next().unwrap();
    assert!(!rows.contains('%'), "{shown}");
    assert_eq!(page(&doc, &PIPE), "");
}

// Property: an answer with no row says why in the place of the rows on a terminal, and beside the empty output of a pipe:
// its word, the day of the first rows, or the set that lacks the pair. It says "no rows" only where it is known that none
// exists. Source of truth: docs/spec/statistics.md#not-known.
#[test]
fn an_answer_with_no_row_says_why() {
    fn says<D: Paged>(doc: &D, why: &str) {
        let shown = page(doc, &TTY);
        // its lines are cut at the width
        let words = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains(&format!("{DASH} {why}")), "{shown}");
        assert!(!shown.contains("no rows"), "{shown}");
        fits(why, &shown);
        assert_eq!(page(doc, &PIPE), "");
    }
    fn beside<D: Paged>(doc: &D, why: &str) {
        let notes = stats::notes(doc, &PIPE);
        assert!(notes.contains(&format!("missing\t{why}")), "{notes:?}");
    }
    let doc: RelayReachDoc = changed("stats.relay_reach", |doc| {
        (doc["items"], doc["missing"]) = (Value::Null, json!({ "items": "not_measured" }));
    });
    says(&doc, "not measured here");
    beside(&doc, "items: not measured here");
    let doc = first_spread();
    let first = "not yet: an event has 7 days to arrive, so the first rows are those of insert day 2026-12-17";
    says(&doc, first);
    beside(&doc, &format!("items: {first}"));
    let doc: OverlapDoc = changed("stats.overlap", |doc| {
        doc["items"] = json!([]);
        doc["not_stored"] = json!([{ "month": "2026-11", "recipe": 13 }]);
    });
    says(&doc, "not among the 1,000 largest");
    beside(&doc, "2026-11: not among the 1,000 largest (SQL recipe 13)");
}

/// The columns that a line may take: the citation keeps a longer word whole, and so does the cursor.
fn fits(name: &str, text: &str) {
    let text = text.split("\ncite\n").next().unwrap();
    for line in text.lines().filter(|line| !line.starts_with("next: ")) {
        assert!(width(line) <= WIDTH, "{name}: {line}");
    }
}

/// Property: the relays that an author writes to have the time of their counts: the last days, or its newest events and
/// from when, where the check leaves out older ones. Source of truth: the document of the core and
/// docs/spec/api.md#outbox-newest.
#[test]
fn author_counts_say_their_time() {
    let of_author = |doc: &AuthorDoc| {
        let text = of_author(doc, &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let whole = of_author(&golden("author"));
    assert!(whole.contains("seen 54 of 61 in 90 d (89 %)"), "{whole}");
    let mut doc: AuthorDoc = golden("author");
    doc.checked_from = Some(1_796_083_200);
    let cut = of_author(&doc);
    let of_newest = "seen 54 of 61 in its newest 1,000 since 2026-12-01 (89 %)";
    assert!(
        cut.contains(of_newest) && !cut.contains("61 in 90 d"),
        "{cut}"
    );
}

// Property (docs/spec/api.md#res-coverage): the list says after its last insert day that a table of its items failed, why and
// for which relay, and when it is tried again; that nobody knows it, when it was not read; and no such line when none
// failed. Source of truth: the failure written here.
#[test]
fn a_failed_coverage_is_said() {
    let failed = |doc: &mut Value| {
        doc["failed"] = json!({ "table": "coverage_month", "waits_for": null, "why": "memory", "months": [],
            "reason": "there was not enough memory for relay 1 alone", "since_ms": 1_796_785_200_000_i64, "tries": 2,
            "tried_ms": 1_796_785_200_000_i64, "next_ms": null });
    };
    let whole = of_coverage(&changed("coverage", |_| ()), &TTY);
    let said = of_coverage(&changed("coverage", failed), &TTY);
    let added: Vec<&str> = said.lines().filter(|line| !whole.contains(line)).collect();
    assert_eq!(added.len(), 2, "{said}");
    assert!(added[0].starts_with("coverage_month failed"), "{said}");
    assert!(added[0].contains("relay 1 alone"), "{said}");
    let in_doubt = |doc: &mut Value| doc["missing"] = json!({ "failed": "not_read" });
    let said = of_coverage(&changed("coverage", in_doubt), &TTY);
    let added: Vec<&str> = said.lines().filter(|line| !whole.contains(line)).collect();
    assert_eq!(
        added,
        ["missing a count that failed: unknown: PostgreSQL does not answer"]
    );
}

// Property: no line of a text is wider than 80 columns, with a relay URL of 200 characters, an author with 30 write
// relays, counts of 13 digits, and a month of 49,995 relays and 99.99 billion events. Source of truth:
// docs/spec/cli.md#first-screen, rule 1.
#[test]
fn first_screen_fits() {
    let far = format!("wss://{}.example.org/", "a".repeat(181));
    assert_eq!(far.len(), 200);
    let large = 9_999_999_999_999_u64;
    let doc: AuthorDoc = changed("author", |doc| {
        let relay = doc["relay_list"][0].clone();
        let relays = (0..30).map(|i| {
            let mut relay = relay.clone();
            relay["relay"] = if i == 0 {
                far.clone()
            } else {
                format!("wss://r{i}.example.org")
            }
            .into();
            relay
        });
        doc["relay_list"] = relays.collect();
        doc["found_on"][1]["relay"] = far.clone().into();
        doc["found_on"][1]["events"] = large.into();
        doc["profile"]["content"] =
            json!({ "name": "n ".repeat(80), "about": "words ".repeat(90), "nip05": far })
                .to_string()
                .into();
        doc["events"]["total"] = large.into();
        doc["marked"] = json!({ "deletion_requested": large, "vanish_requested": large, "expired": large, "replaced": large });
    });
    let text = of_author(&doc, &TTY);
    fits("author", &text);
    let first = text
        .lines()
        .position(|line| line.starts_with("writes to  "))
        .unwrap();
    let relays = text
        .lines()
        .skip(first)
        .take_while(|line| !line.starts_with("found on"));
    assert_eq!(
        relays.filter(|line| line.contains("wss://r")).count(),
        29,
        "{text}"
    );

    let mut doc = events_page();
    doc.items.as_mut().unwrap()[0].event.content = Some(format!("{far} ").repeat(3));
    fits("query", &of_events(&doc, &TTY));
    let month = |doc: &mut Value| {
        let item = &mut doc["items"][0];
        for field in [
            "relays_covered",
            "partial",
            "refused",
            "paused",
            "not_asked",
        ] {
            item[field] = 9_999.into();
        }
        (item["relays_collected"], item["low_coverage"]) = (49_995.into(), true.into());
        item["events"] = 99_990_000_000_u64.into();
    };
    fits(
        "coverage --by month",
        &of_coverage(&changed("coverage", month), &TTY),
    );
    fits("coverage --by relay", &of_coverage(&by_relay(), &TTY));
    let doc: StatsEventsDoc = changed("stats.events", |doc| {
        (doc["items"][0]["events"], doc["items"][0]["received_bytes"]) =
            (large.into(), large.into());
        doc["coverage"][0]["low_coverage"] = true.into();
    });
    fits("stats events", &page(&doc, &TTY));
    let doc: AuthorVolumeDoc = changed("stats.author_volume", |doc| {
        for field in ["authors", "events", "in_no_other"] {
            doc["items"][0][field] = large.into();
        }
        doc["items"][0]["name"] = "a name of the registry with many words".into();
    });
    fits("stats author-volume", &page(&doc, &TTY));
    let doc: StatsDelayDoc = changed("stats.delay", |doc| {
        for field in ["events", "events_live"] {
            doc["items"][0][field] = 99_990_000_000_u64.into();
        }
        let month = json!({ "from_s": 2_097_152, "to_s": 4_194_304 });
        doc["items"][0]["p95_s"] = month;
        doc["not_recorded"] = json!(["2026-08", "2026-09"]);
    });
    fits("stats delay", &page(&doc, &TTY));
    let doc: KindsDoc = changed("kinds", |doc| {
        doc["items"][0]["name"] = "a name of the registry with many words".into();
        doc["items"][1]["kind_max"] = 65_535.into();
    });
    fits("kinds", &kinds::kinds(&doc, &TTY));
    let doc: ReplicationDoc = changed("stats.replication", |doc| {
        doc["coverage"][0]["low_coverage"] = true.into();
        doc["not_recorded"] = json!(["2026-08", "2026-09"]);
    });
    fits("stats replication", &page(&doc, &TTY));
    let doc: OverlapDoc = changed("stats.overlap", |doc| {
        (doc["items"][0]["relay_a"], doc["items"][0]["shared"]) =
            (far.clone().into(), large.into());
        doc["groups"]["months"][0]["joined"] = json!(vec![[far.clone(), far.clone()]; 9]);
        doc["not_stored"] = json!([{ "month": "2026-10", "recipe": 13 }]);
    });
    fits("stats overlap", &page(&doc, &TTY));
    let doc: StatsRelayDoc = changed("stats.relay", |doc| doc["relay"] = far.clone().into());
    fits("stats relay", &stats::relay(&doc, &TTY));
    fits(
        "stats authors",
        &page(&golden::<AuthorsDoc>("stats.authors"), &TTY),
    );
    let doc: CitedDoc = changed("stats.cited", |doc| {
        let item = &mut doc["items"][0];
        for field in [
            "authors",
            "ranked",
            "replies",
            "quotes",
            "reactions",
            "reposts",
            "zaps",
        ] {
            item[field] = 1_000_000.into();
        }
        (item["event"]["kind"], item["event"]["content"]) = (39_701.into(), far.clone().into());
    });
    fits("stats cited", &page(&doc, &TTY));
    fits(
        "stats deletions",
        &page(&golden::<DeletionsDoc>("stats.deletions"), &TTY),
    );
    let doc: StatsIndexDoc = changed("stats", |doc| {
        let items = doc["items"].as_array_mut().unwrap().iter_mut();
        // some questions have no number of now
        for now in items
            .map(|item| &mut item["now"])
            .filter(|now| now.is_object())
        {
            (now["low_coverage"], now["coverage_changed"]) = (true.into(), true.into());
            now["change"] = json!(1234.5);
        }
        doc["items"][0]["now"]["value"] = large.into();
        let every = [
            "events.now",
            "replication",
            "authors.now",
            "author-volume.now",
            "cited",
            "delay",
            "deletions",
            "overlap",
            "relay",
        ];
        doc["missing"] = every
            .map(|q| (q.to_owned(), json!("not_yet")))
            .into_iter()
            .collect();
    });
    fits("stats", &stats::index(&doc, &TTY));
    let doc: StatsSummaryDoc = changed("stats.summary", |doc| {
        doc["items"][2]["name"] = "events_on_relays_total".into();
        doc["items"][2]["coverage_changed"] = true.into();
        for end in ["first", "last"] {
            doc["items"][2][end]["value"] = large.into();
            doc["changes"][0][end.replace("first", "before")]["value"] = large.into();
        }
    });
    fits("stats summary", &page(&doc, &TTY));

    let doc: ArrivalSpreadDoc = changed("stats.arrival_spread", |doc| {
        let item = doc["items"].as_array_mut().unwrap().last_mut().unwrap();
        let bucket = item["max_ms"].clone();
        let events = json!(99_990_000);
        (item["kind"], item["events"]) = (65_535.into(), events.clone());
        (item["p50_ms"], item["p95_ms"]) = (bucket.clone(), bucket.clone());
        item["buckets"] = json!([bucket]);
        item["buckets"][0]["events"] = events;
    });
    fits("stats arrival-spread", &page(&doc, &TTY));
    let doc: SpotChecksDoc = changed("stats.spot_checks", |doc| {
        doc["items"][0]["relay"] = far.clone().into();
        for claim in ["announced", "claimed_absent"] {
            for field in ["served", "not_served", "not_checkable"] {
                doc["items"][0][claim][field] = large.into();
            }
        }
        doc["items"][0]["announced"]["not_served_share"] = json!(0.5);
        doc["items"][0]["claimed_absent"]["served_share"] = json!(0.5);
    });
    fits("stats spot-checks", &page(&doc, &TTY));
    let doc: DeletionComplianceDoc = changed("stats.deletion_compliance", |doc| {
        let item = &mut doc["items"][0];
        (item["relay"], item["kind"]) = (far.clone().into(), 65_535.into());
        item["told"] = 39_996_000.into();
        for field in ["still_served", "still_announced", "removed", "unknown"] {
            item[field] = 9_999_000.into();
        }
    });
    fits("stats deletion-compliance", &page(&doc, &TTY));
    let doc: NoHolderLeftDoc = changed("stats.no_holder_left", |doc| {
        let item = doc["items"].as_array_mut().unwrap().last_mut().unwrap();
        item["events"] = 99_990_000_000_u64.into();
        for field in ["none_left", "caused", "not_audited"] {
            item[field] = 33_330_000_000_u64.into();
        }
    });
    fits("stats no-holder-left", &page(&doc, &TTY));
    let doc: SelectiveAbsenceDoc = changed("stats.selective_absence", |doc| {
        let item = &mut doc["items"][0];
        (item["relay"], item["kind"]) = (far.clone().into(), 65_535.into());
        for field in ["expected", "audited"] {
            item[field] = 99_990_000_u64.into();
        }
        for field in ["refused_or_never", "removed"] {
            item[field] = 49_995_000_u64.into();
        }
        (item["missing_share"], item["missing"]) = (json!(1.0), json!({}));
        let item = &mut doc["items"][1];
        (item["expected"], item["audited"]) = (99_990_000_u64.into(), 0.into());
        item["missing"] = json!({});
        for field in [
            "removed",
            "missing_share",
            "refused_or_never",
            "authors_standing_out",
        ] {
            item[field] = Value::Null;
            item["missing"][field] = "not_audited".into();
        }
        doc["authors"] = json!([]);
    });
    fits("stats selective-absence", &page(&doc, &TTY));
    let doc: RelayReachDoc = changed("stats.relay_reach", |doc| {
        let item = &mut doc["items"][0];
        (item["relay"], item["checks"]) = (far.clone().into(), 263_520.into());
        (item["open_p50_ms"], item["read_p50_ms"]) = (59_000.into(), 59_000.into());
    });
    fits("stats relay-reach", &page(&doc, &TTY));
    // a month of 1,000 bitcoin, whole and by receiver, on each width that shows one more column
    let class = json!({ "count": 999_999, "msat": 99_999_999_999_999_u64 });
    for name in ["target", "month"] {
        let mut doc = serde_json::to_value(golden::<ZapsDoc>("stats.zaps")).unwrap();
        if name == "month" {
            doc = serde_json::to_value(zaps_by_month()).unwrap();
        }
        let item = &mut doc["items"][usize::from(name == "month")];
        for field in ["receipts", "invalid", "repeated", "implausible", "unknown"] {
            item[field] = 999_999.into();
        }
        (item["self"], item["receiver_signed"]) = (class.clone(), class.clone());
        (item["msat"], item["p50_msat"]) = (class["msat"].clone(), 999_999_999.into());
        let doc: ZapsDoc = serde_json::from_value(doc).unwrap();
        for wide in [80, 104, 120, 150, 180, 230] {
            let shown = page(&doc, &Style { width: wide, ..TTY });
            let shown = shown.split("\ncite\n").next().unwrap();
            for line in shown.lines() {
                assert!(width(line) <= wide, "{name}, {wide}: {line}");
            }
            assert!(shown.contains("99,999,999,999.999"), "{shown}");
        }
    }
}

// Property: `stats` has one line for each question, with the question in words: those with a number first, with the
// number of the last month; one that is not there is under them with its reason, never a zero, and a change over two
// coverages says so. Every question is whole, however long a name of the other part is. With `-v` each has what it
// counts. `stats summary` prints the first value where it is another one, what changed, and the names that this build
// does not know. A pipe has the bare values, and no unit in them. Source of truth: the golden documents, whose numbers
// are by hand; docs/spec/web.md#states.
#[test]
fn headlines_in_words() {
    let index: StatsIndexDoc = changed("stats", |doc| {
        doc["items"][0]["now"]["coverage_changed"] = true.into();
        doc["items"][2]["now"] = Value::Null;
        doc["missing"]["authors.now"] = "not_yet".into();
        let lists = doc["items"].as_array_mut().unwrap();
        lists.last_mut().unwrap()["question"] = "deletion-compliance".into();
    });
    let text = stats::index(&index, &TTY);
    for item in &index.items {
        let line = text.lines().find(|line| line.contains(&item.asks)).unwrap();
        // "author-volume" and "deletion-compliance" are the longest names of the two parts
        let after = if item.now.is_some() { 15 } else { 21 };
        assert_eq!(line.find(&item.asks), Some(after), "{text}");
    }
    let of = |start: &str| {
        let line = text.lines().find(|l| l.starts_with(start)).unwrap();
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(
        of("events "),
        "events How many events were published? 56,204,118 +7.7 %"
    );
    assert_eq!(
        of("replication "),
        "replication How many notes are on one relay only? 46.6 % -3.0 %"
    );
    assert_eq!(of("authors "), "authors How many keys published?");
    assert!(text.starts_with("                "), "{text}");
    assert_eq!(text.lines().next().unwrap().trim(), "NOVEMBER 2026  CHANGE");
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let other = words.matches("so the change can be that of the collector");
    assert_eq!(other.count(), 1, "{text}");
    let detail = stats::index(&index, &DETAIL);
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    for item in &index.items {
        assert_eq!(words.matches(&item.asks).count(), 1, "{}", item.asks);
        assert!(!words.contains(&item.meaning), "{}", item.meaning);
        assert!(detail.contains(&item.meaning), "{}", item.meaning);
    }
    assert_eq!(
        text.lines()
            .skip_while(|l| !l.starts_with("missing"))
            .collect::<Vec<_>>(),
        [
            "missing    delay: not recorded",
            "           the number of authors: not counted yet",
            "complete   to 2026-12-09",
            "more       bigbrotr stats <question>"
        ]
    );
    assert_eq!(
        stats::no_answer(&index),
        [
            "missing\tdelay: not recorded",
            "missing\tthe number of authors: not counted yet"
        ]
    );
    let piped = stats::index(&index, &PIPE);
    assert_eq!(piped.lines().count(), 9, "{piped}");
    let first = "events\t2026-11-01\t56204118\t0.07696657988331673\t2026-12-09\tevents\tpublished\tPublished events by kind";
    assert!(piped.starts_with(first), "{piped}");
    assert!(
        piped.contains("\nauthors\t—\t—\t—\t2026-12-09\t—\tkeys\t"),
        "{piped}"
    );

    let summary: StatsSummaryDoc = changed("stats.summary", |doc| {
        doc["items"][0]["first"] = doc["items"][0]["last"].clone();
        let shares = |value: f64| json!({ "value": value, "as_of": "2026-12-09" });
        doc["changes"].as_array_mut().unwrap().push(json!({
            "what": "coverage_fell", "name": null, "start": "2026-11-01", "before": shares(0.9), "last": shares(0.84)
        }));
        let names = doc["unknown_names"].as_array_mut().unwrap();
        names.push("relays_to_come".into());
    });
    let text = page(&summary, &TTY);
    assert_eq!(text.matches("first shown as").count(), 4, "{text}");
    for line in [
        "\nevents_total     —            684,120,977  2026-12-09       —\n",
        "\n  first shown as 51,004,118 on 2026-11-01\n",
        "\nrevised    events_month from 2026-10-01: 51,640,022 on 2026-12-02, 52,187,430 on\n           2026-12-09\n",
    ] {
        assert!(text.contains(line), "{line}{text}");
    }
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let fell =
        " coverage month from 2026-11-01: 84 % of the relays covered, 90 % the month before ";
    assert!(words.contains(fell), "{text}");
    let unknown = " unknown relays_gone, relays_to_come: not shown, another build wrote it ";
    assert!(words.contains(unknown), "{text}");
    let piped = page(&summary, &PIPE);
    let last = piped.lines().last().unwrap();
    let want = "one_relay_share\t2026-11-01\t0.46578774811643026\t2026-12-09\t-0.029608858090770265\tshare\t0.47\t2026-12-01\tfalse\t1294\t1482\tfalse";
    assert_eq!(last, want);
}

// Property: an answer says how to cite it with `--cite` and with `-v`, and else not. The lines of the citation, joined by a space, are the `cite` of the document, a name of many words and a
// relay longer than a line included; in a pipe it is one line, for stderr. Source of truth: the field.
#[test]
fn cite_is_whole() {
    let long = format!("wss://{}.example.org", "a".repeat(200));
    let named = "An observatory with a name of many words that is longer than a line of the terminal (npub1x)";
    for cite in [
        golden::<StatsEventsDoc>("stats.events").citation.cite,
        format!("{named} · bigbrotr 0.4.0 · bigbrotr stats relay {long} --as-of 2026-12-09"),
        "one".to_owned(),
    ] {
        let doc: StatsEventsDoc = changed("stats.events", |doc| doc["cite"] = cite.clone().into());
        for plain in [page(&doc, &TTY), stats::notes(&doc, &PIPE).join("\n")] {
            assert!(!plain.contains(&cite) && !plain.contains("cite"), "{plain}");
        }
        assert!(page(&doc, &DETAIL).contains("\ncite\n"));
        let text = page(&doc, &CITE);
        let (_, lines) = text.split_once("\ncite\n").unwrap();
        assert_eq!(
            lines.lines().collect::<Vec<&str>>().join(" "),
            cite,
            "{text}"
        );
        let over = lines.lines().filter(|line| width(line) > WIDTH);
        assert!(over.clone().all(|line| line == long), "{text}");
        assert!(!page(&doc, &PIPE).contains("cite"));
        assert_eq!(
            stats::notes(&doc, &Style { cite: true, ..PIPE }).last(),
            Some(&format!("cite\t{cite}"))
        );
    }
}

// Property: the lines of a pipe for stderr are those of one answer, whatever its pages: how far it is complete once, of the
// last page, with the lines after it; each other line of any page once, before it. Source of truth: docs/spec/cli.md#stats,
// the lines written here.
#[test]
fn notes_of_a_walk() {
    let page = |month: &str, low: &str| -> Vec<String> {
        let low = (!low.is_empty()).then(|| format!("coverage\tlow: few of the relays in {low}"));
        let ends = [
            format!("complete\tto 2026-12-09\t{month} covered"),
            "all\tbigbrotr stats events --since all".to_owned(),
            "cite\tas asked".to_owned(),
        ];
        let kept = "kept\t2026-01: kept".to_owned();
        [kept].into_iter().chain(low).chain(ends).collect()
    };
    let mut said = Vec::new();
    for (month, low) in [
        ("2026-02", "2026-02"),
        ("2026-05", ""),
        ("2026-07", "2026-06"),
    ] {
        stats::notes_of_walk(&mut said, page(month, low));
    }
    let want = [
        "kept\t2026-01: kept",
        "coverage\tlow: few of the relays in 2026-02",
        "coverage\tlow: few of the relays in 2026-06",
        "complete\tto 2026-12-09\t2026-07 covered",
        "all\tbigbrotr stats events --since all",
        "cite\tas asked",
    ];
    assert_eq!(said, want);
}

// Property: a pipe has the rows alone, bare and tab-separated, a page after another too; what stands under them on a
// terminal comes once, after the last page. Source of truth: docs/spec/cli.md#output.
#[test]
fn rows_of_a_pipe() {
    let doc: StatsEventsDoc = golden("stats.events");
    let rows = [
        (28, 502_118, 141_204_410),
        (29, 488_904, 130_512_004),
        (30, 471_330, 127_903_311),
    ]
    .map(|(day, events, bytes)| format!("2026-11-{day}\t1\tshort text note\t{events}\t{bytes}\n"))
    .concat();
    assert_eq!(page(&doc, &PIPE), rows);
    let mut listing = Listing::default();
    (listing.all, listing.more) = (true, true);
    let first = stats::answer(&doc, &TTY, &mut listing);
    listing.more = false;
    let last = stats::answer(&doc, &TTY, &mut listing);
    assert!(
        first.contains("DAY") && !first.contains("relays covered"),
        "{first}"
    );
    assert!(
        !last.contains("DAY") && last.matches("relays covered ").count() == 1,
        "{last}"
    );
    let relay = stats::relay(&golden("stats.relay"), &PIPE);
    assert!(
        relay.starts_with("events\t2026-11-30\t1302118\nkinds\t2026-11\t1\t9104331\n"),
        "{relay}"
    );
    let parts: Vec<&str> = stats_parts(&relay);
    assert_eq!(
        parts,
        [
            "events",
            "kinds",
            "seen on no other",
            "arrival delay",
            "removals",
            "overlap",
            "reach"
        ]
    );
}

fn stats_parts(text: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = text
        .lines()
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    parts.dedup();
    parts
}

// Property: what has no number has its word and never a zero: a part that is missing, a month with provenance off, an
// answer with no row, a table that is being rebuilt. Source of truth: docs/spec/web.md#states.
#[test]
fn words_of_what_is_missing() {
    let doc: DeletionsDoc = changed("stats.deletions", |doc| {
        (doc["targets"], doc["marked"], doc["items"]) = (Value::Null, Value::Null, json!([]));
        doc["missing"] =
            json!({ "targets": "not_kept_per_insert_day", "marked": "not_kept_per_insert_day" });
        doc["rebuilding"] =
            json!({ "since_ms": 1_796_812_937_104_i64, "good_as_of": "2026-12-08" });
    });
    let text = page(&doc, &TTY);
    for line in [
        "—  no rows\n",
        "\nmissing    marked, targets: not kept by day\n",
        "rebuilding since 2026-12-09 10:42:17 UTC; numbers as of 2026-12-08\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    let doc: ReplicationDoc = changed("stats.replication", |doc| {
        doc["not_recorded"] = json!(["2026-08", "2026-09"]);
    });
    let text = page(&doc, &TTY);
    assert!(
        text.contains("\nmissing    2026-08, 2026-09: not recorded\n"),
        "{text}"
    );
    let doc: AuthorDoc = changed("author", |doc| {
        (doc["marked"], doc["months"], doc["found_on"]) = (Value::Null, Value::Null, Value::Null);
        doc["missing"] =
            json!({ "marked": "over_budget", "found_on": "not_recorded", "months": "over_budget" });
    });
    let text = of_author(&doc, &TTY);
    assert!(text.contains("\nevents     1,840 published\n"), "{text}");
    let missing = "missing    found on: not recorded
           marked, months: over budget
";
    assert!(text.contains(missing), "{text}");
    let quiet = Style { quiet: true, ..TTY };
    assert!(of_author(&doc, &quiet).starts_with("npub1"));
}

// Property: a profile is stranger text: no byte of it moves the cursor or hides a character, and a content that is no
// object of NIP-01 is left out. Source of truth: docs/spec/security.md#output.
#[test]
fn profile_is_inert() {
    let hostile = "\u{1b}[2J\u{202e}mara\n\tfake line";
    let doc: AuthorDoc = changed("author", |doc| {
        doc["profile"]["content"] = json!({ "name": hostile, "about": hostile })
            .to_string()
            .into();
    });
    for style in [&TTY, &PIPE] {
        let text = of_author(&doc, style);
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text}");
        assert!(
            !text.lines().any(|line| line.starts_with("\tfake")),
            "{text}"
        );
    }
    let doc: AuthorDoc = changed("author", |doc| doc["profile"]["content"] = "[1, 2".into());
    let text = of_author(&doc, &TTY);
    assert!(
        text.contains("\nprofile    kind 0 of 2026-11-18 · 4 versions\n"),
        "{text}"
    );
}

/// The text of `pages` on a terminal with `--all`: one table and one footer.
fn walk<D: Paged>(pages: &[D], style: &Style) -> String {
    let mut listing = Listing::default();
    listing.all = true;
    let mut s = String::new();
    for (i, page) in pages.iter().enumerate() {
        listing.more = i + 1 < pages.len();
        s.push_str(&stats::answer(page, style, &mut listing));
    }
    s
}

/// The cells of the bar on each line that has one.
fn bars(text: &str) -> Vec<usize> {
    let bar = |line: &str| line.chars().filter(|c| *c == '█').count();
    text.lines().map(bar).filter(|cells| *cells > 0).collect()
}

// Property: a cited event that was not looked up says so, never that this record lacks it. Source of truth:
// docs/spec/api.md#extras, and the golden document with `stored` null.
#[test]
fn a_cited_event_that_was_not_read() {
    let doc: CitedDoc = changed("stats.cited", |doc| {
        doc["items"][1]["stored"] = Value::Null;
    });
    let text = page(&doc, &TTY);
    let says = "31 ranked · not looked up for this answer";
    assert!(text.contains(says), "{text}");
    assert!(
        !text.contains("not in this record") && !text.contains("--only stored"),
        "{text}"
    );
}

// Property: the pages of a walk are one table: the first one says for all whether a row has a bar, and the longest bar is
// that of its largest number; so no later page has another number of columns or another scale, and a bar never cuts a
// name. Source of truth: docs/spec/cli.md#stats; the lengths by hand, 20 cells for the first number.
#[test]
fn bars_of_a_walk_are_of_one_table() {
    const WIDE: Style = Style { width: 120, ..TTY };
    const LESS: Style = Style { width: 100, ..TTY };
    let of = |authors: &[u64]| -> CitedDoc {
        changed("stats.cited", |doc| {
            let item = doc["items"][1].clone();
            let items = authors.iter().map(|n| {
                let mut item = item.clone();
                item["authors"] = json!(n);
                item
            });
            doc["items"] = items.collect();
        })
    };
    let text = walk(&[of(&[8_000, 4_000]), of(&[400, 300]), of(&[200])], &WIDE);
    assert_eq!(bars(&text), [20, 10, 1, 1, 1], "{text}");
    for width in [60, 71, 72] {
        let text = page(&of(&[8_000, 4_000]), &Style { width, ..TTY });
        // the sentences under the table are written for 80 columns
        let table = text.lines().take_while(|line| !line.is_empty());
        let longest = table.map(|line| line.chars().count()).max();
        assert!(longest <= Some(width), "{longest:?} of {width}\n{text}");
        assert_eq!(text.contains("  KIND  "), width == 72, "{text}");
    }
    let rows = text.lines().filter(|line| line.contains("5c83da77"));
    let ends: Vec<usize> = rows.map(|line| line.chars().count()).collect();
    assert_eq!(ends.len(), 5, "{text}");
    assert!(ends.iter().all(|end| *end == ends[0]), "{text}");

    let of = |events: &[u64]| -> StatsEventsDoc {
        changed("stats.events", |doc| {
            let item = doc["items"][0].clone();
            let items = events.iter().map(|n| {
                let mut item = item.clone();
                item["events"] = json!(n);
                item
            });
            doc["items"] = items.collect();
        })
    };
    // a first page that has the largest first by chance is no ranking: the next one has a larger number
    let more = |events: &[u64], link: &str| {
        let mut doc = of(events);
        doc.page.next = Some("eyJrIjpb".to_owned());
        doc.page.links.self_ = Some(link.to_owned());
        doc
    };
    let text = walk(
        &[more(&[100, 50], "/v1/stats/events"), of(&[400, 200])],
        &WIDE,
    );
    assert!(bars(&text).is_empty(), "{text}");
    let text = walk(
        &[
            more(&[400, 200], "/v1/stats/events?month=2026-11&sort=events"),
            of(&[100, 50]),
        ],
        &WIDE,
    );
    assert_eq!(bars(&text), [20, 10, 5, 3], "{text}");
    let text = walk(&[of(&[5, 900, 7]), of(&[90, 4])], &WIDE);
    assert!(bars(&text).is_empty(), "{text}");
    assert_eq!(text.matches("short text note").count(), 5, "{text}");

    let doc: AuthorVolumeDoc = changed("stats.author_volume", |doc| {
        let mut most = doc["items"][0].clone();
        (most["authors"], most["events"]) = (1_412_806.into(), 114_809_521.into());
        doc["items"] = json!([most, doc["items"][0]]);
    });
    for (style, rows) in [(&LESS, 0), (&WIDE, 2)] {
        let text = page(&doc, style);
        assert_eq!(bars(&text).len(), rows, "{text}");
        assert_eq!(text.matches("short text note").count(), 2, "{text}");
    }
}

// Property: an answer says which periods its rows are of: an answer by week with no start has 12 months, that of a relay
// 30 days beside its months, `cited` one insert day, on a terminal and in a pipe; a walk names the last month of all,
// once. Source of truth: docs/spec/api.md#res-stats, "Which periods an answer holds"; the ends by hand.
#[test]
fn an_answer_names_its_periods() {
    let said = |text: &str, notes: Vec<String>, want: &str| {
        assert!(text.contains(want), "{text}");
        let notes = notes.join("\n").replace('\t', " · ");
        assert!(notes.contains(want), "{notes}");
    };
    for (since, until, want) in [
        (
            "2026-01-01",
            "2026-12-09",
            "the last 12 months · 2026-01-01 to",
        ),
        (
            "2025-11-01",
            "2026-10",
            "the last 12 months · 2025-11-01 to",
        ),
        ("2026-01", "2026-12", "the last 12 months · 2026-01 to"),
        (
            "2026-11-10",
            "2026-12-09",
            "the last 30 days · 2026-11-10 to",
        ),
        ("2026-10-02", "2026-10", "the last 30 days · 2026-10-02 to"),
    ] {
        let doc: AuthorsDoc = changed("stats.authors", |doc| {
            doc["range"] = json!({ "since": since, "until": until, "wider": "bigbrotr stats authors --since all" });
        });
        said(&page(&doc, &TTY), stats::notes(&doc, &PIPE), want);
    }
    // the command for every period has the insert day of the answer only where it is not the newest one
    for (newest, want) in [
        ("2026-12-09", "--since all"),
        ("2026-12-10", "--since all --as-of 2026-12-09"),
    ] {
        let doc: StatsEventsDoc = changed("stats.events", |doc| {
            let wider = "bigbrotr stats events --since all --as-of 2026-12-09";
            doc["range"] = json!({ "since": "2026-01", "until": "2026-12", "wider": wider });
            doc["complete_to"] = newest.into();
        });
        let want = format!("bigbrotr stats events {want}");
        let text = page(&doc, &TTY);
        assert!(text.lines().any(|line| line.ends_with(&want)), "{text}");
        let notes = stats::notes(&doc, &PIPE);
        assert!(notes.contains(&format!("all\t{want}")), "{notes:?}");
    }
    let doc: StatsRelayDoc = changed("stats.relay", |doc| {
        doc["range"] = json!({ "since": "2026-01", "until": "2026-12", "wider": "bigbrotr stats relay wss://relay.example.com --since all" });
    });
    let notes = stats::notes(&doc, &PIPE);
    said(&stats::relay(&doc, &TTY), notes, "by day: the last 30 days");
    let named = golden::<StatsRelayDoc>("stats.relay");
    assert!(!stats::relay(&named, &TTY).contains("30 days"));
    let doc: CitedDoc = golden("stats.cited");
    let notes = stats::notes(&doc, &PIPE);
    said(
        &page(&doc, &TTY),
        notes,
        "what arrived here on 2026-12-09 alone",
    );

    let of = |month: &str, relays: u64| -> StatsEventsDoc {
        changed("stats.events", |doc| {
            let coverage = &mut doc["coverage"][0];
            (coverage["month"], coverage["relays_covered"]) = (month.into(), relays.into());
        })
    };
    let text = walk(&[of("2026-10", 10), of("2026-11", 11)], &TTY);
    assert_eq!(text.matches("complete").count(), 1, "{text}");
    assert_eq!(text.matches("relays covered").count(), 1, "{text}");
    assert!(text.contains("covered 11 of 1,482 in 2026-11"), "{text}");
}

// Property: an answer of which nobody knows whether a run failed says so on its line `missing`, with the one cause: a role
// that does not run is named, and no database. Source of truth: docs/spec/statistics.md#failed.
#[test]
fn a_failure_that_nobody_knows() {
    let count = "a count that failed";
    for (path, what, word, cause) in [
        ("failed", count, "not_measured", "maintain does not run"),
        (
            "failed",
            count,
            "not_yet",
            "maintain has not read the state of its jobs yet",
        ),
        ("failed", count, "not_read", "PostgreSQL does not answer"),
        (
            "failed.next_ms",
            "the next try",
            "not_measured",
            "maintain does not run",
        ),
    ] {
        let ranked: RankDoc = changed("rank", |doc| {
            doc["missing"] = json!({ path: word });
        });
        let text = of_rank(&ranked, &TTY);
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!("missing {what}: unknown: {cause} ");
        assert!(words.contains(&line), "{text}");
    }
}
