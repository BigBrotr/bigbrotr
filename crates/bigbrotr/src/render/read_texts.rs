//! The texts of the read commands on their documents, and their reference screens.

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{
    AuthorDoc, CoverageDoc, EventsDoc, FirstCount, KindRange, KindsDoc, Missing, Period, RankDoc,
    RankEstimateDoc,
};
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_query::ReadError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::examples::golden;
use super::form::Listing;
use super::screen::{WIDTH, width};
use super::screens::{PIPE, Reference, TTY};
use super::{author, coverage, kinds, query, rank};
use crate::cli::Style;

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

/// The example document of `name` with `change` made to it.
fn changed<D: Serialize + DeserializeOwned>(name: &str, change: impl FnOnce(&mut Value)) -> D {
    let mut doc = serde_json::to_value(golden::<D>(name)).unwrap();
    change(&mut doc);
    serde_json::from_value(doc).unwrap()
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
    same("rank", &golden("rank"), of_rank);
    same("rank --from", &golden("rank_estimate"), rank::estimate);
    same("kinds", &golden("kinds"), kinds::kinds);
}

/// How far back history is on a relay whose oldest event is of 2021-03.
fn reach(state: &str, t_from: u64) -> Value {
    json!({ "state": state, "state_ms": 1_796_812_930_000_i64, "t_from": t_from, "uncovered_s": 0,
            "oldest_event": 1_614_556_800 })
}

fn by_relay() -> CoverageDoc {
    changed("coverage", |doc| {
        let window = |from: u64, to: u64, status: &str| json!({ "t_from": from, "t_to": to, "outcome": status });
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
            window(1_704_067_200, 1_796_083_200, "complete"),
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
        let window = |status: &str| json!([{ "t_from": 1_704_067_200, "t_to": 1_796_860_800, "outcome": status }]);
        doc["items"] = json!([{
            "relay": "wss://relay.nostr.bg", "history": reach("done", 0), "covered_of_asked": 1.0, "windows": window("complete"), "refused": 4,
            "methods": [
                { "method": "neg", "covered_of_asked": 0.0, "windows": window("refused"), "refused": 4 },
                { "method": "req", "covered_of_asked": 1.0, "windows": window("complete"), "refused": 0 },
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

/// The screens of the read commands, most of them from the documents of docs/spec/api.md.
pub(crate) fn references() -> Vec<Reference> {
    let doc: AuthorDoc = golden("author");
    let npub = of_author(&doc, &PIPE);
    let npub = npub.lines().next().unwrap();
    let npub = npub.strip_prefix("npub\t").unwrap().to_owned();
    let author = "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1";
    let query = format!("bigbrotr query --authors {author} --limit 3");
    let relays = format!("{query} --with relays");
    let month = "bigbrotr coverage --by month --month 2026-11";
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
        first: Some(Box::new(count)),
        failed: None,
    };
    let no_rank = no_rank.problem().detail;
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
    let rank_failed: RankDoc = changed("rank", |doc| {
        doc["failed"] = json!({
            "table": "rank", "waits_for": null, "why": "memory",
            "reason": "there was not enough memory for it", "months": [], "since_ms": 1_796_785_200_000_i64,
            "tries": 3, "tried_ms": 1_796_792_820_000_i64, "next_ms": 1_796_796_420_000_i64
        });
    });
    let from = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
    let no_seeds: AuthorDoc = changed("author", |doc| {
        (doc["rank"], doc["rank_state"]) = (Value::Null, "no_seeds".into());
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
        Reference::fixed("rank/first-day", "bigbrotr rank", move |_| {
            rank::first_day(&no_rank)
        }),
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

// Property: no line of a text is wider than 80 columns, with a relay URL of 200 characters, an author with 30 write
// relays, counts of 13 digits, and a month of 49,995 relays. Source of truth:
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
        (item["relays_collected"], item["relays_covered"]) = (49_995.into(), 9_999.into());
        item["low_coverage"] = true.into();
    };
    fits(
        "coverage --by month",
        &of_coverage(&changed("coverage", month), &TTY),
    );
    fits("coverage --by relay", &of_coverage(&by_relay(), &TTY));
    let doc: KindsDoc = changed("kinds", |doc| {
        doc["items"][0]["name"] = "a name of the registry with many words".into();
        doc["items"][1]["kind_max"] = 65_535.into();
    });
    fits("kinds", &kinds::kinds(&doc, &TTY));
}

// Property: a part of an author that has no number has its word and never a zero. Source of truth: the document here.
#[test]
fn words_of_what_is_missing() {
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
