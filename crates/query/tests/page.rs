//! The documents of the query core on the engines of compose.yaml: the page and the count of every read path, the four
//! marks of an item, and the kinds that the installation never stores (docs/spec/api.md#res-events, #counts).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "../../bigbrotr/tests/common/schema.rs"]
mod schema;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bigbrotr_core::doc::{DOCUMENTS, EventItem, EventsDoc, Marks, Missing, MissingWord, SeenOn};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::{Budget, Cursor, Filter, Newest, Query};
use bigbrotr_store::testkit::TempDb;
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, anonymous, arrive, bodies, budget, database, direct, done,
    filter, ids_of, merge, next_of, now, query, query_storing, rebuild, rebuild_day, rows, run,
    too_broad,
};
use serde_json::{Value, json};

const E0: u64 = 1_796_100_000_000;
const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// The schema of the document `name`.
fn schema_of(name: &str) -> Value {
    let of = DOCUMENTS.iter().find(|d| d.name == name).unwrap();
    serde_json::to_value((of.schema)()).unwrap()
}

/// The JSON of `doc`, which has to fit the schema of the document `name`.
fn valid(name: &str, doc: &impl serde::Serialize) -> Value {
    let (schema, doc) = (schema_of(name), serde_json::to_value(doc).unwrap());
    let mut errors = Vec::new();
    schema::validate(&schema, &schema, &doc, "$", &mut errors);
    assert!(errors.is_empty(), "{errors:?}: {doc}");
    doc
}

fn keys(v: &Value) -> BTreeSet<&str> {
    let object = v.as_object().unwrap();
    object.keys().map(String::as_str).collect()
}

fn set<const N: usize>(names: [&str; N]) -> BTreeSet<&str> {
    names.into_iter().collect()
}

// Property: every page and count of every read path fits the schema of its document and has the keys of the envelope,
// `next` as text, the plan of its path, and `[]` and `{}` where nothing is skipped or missing; an item has `arrived_ms`
// on a page by arrival alone. Source of truth: the schemas of core::doc under a check independent of the generator,
// and the keys of docs/spec/api.md#pagination, #counts and #res-events, written by hand.
#[tokio::test]
async fn envelope_schema() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    let kind = "if(number % 3 = 0, 30023, 1)";
    let tags = "[['d', 'a'], ['t', 'x']]";
    bodies(&db, "p", 30, [kind, &author, &at, tags]).await;
    for sql in [
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')"
            .to_owned(),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind \
             FROM events"
        ),
    ] {
        run(&db, &sql).await;
    }
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &format!("{E0} + created_at % 3"), "1").await;
    let q = query(&db).await;
    let newest = filter(r#"{"kinds": [1]}"#);
    let id = ids_of(
        &q.events(&newest, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap(),
    )[0]
    .clone();
    for (fields, plan) in [
        (format!(r#""ids": ["{id}"]"#), "id_index"),
        (format!(r#""coordinates": ["30023:{A1}:a"]"#), "address"),
        (
            format!(r#""authors": ["{A1}"], "kinds": [1]"#),
            "events_key",
        ),
        (format!(r#""authors": ["{A1}"]"#), "by_author"),
        (r##""#t": ["x"]"##.to_owned(), "tags"),
        (r#""kinds": [1]"#.to_owned(), "by_time"),
        (format!(r#""since": {T0}"#), "by_time"),
        (
            r#""relay": "wss://r1.example.com""#.to_owned(),
            "relay_sightings",
        ),
        (
            r#""kinds": [1], "sort": "arrived_ms""#.to_owned(),
            "arrival",
        ),
        // an empty page
        (r#""kinds": [9999]"#.to_owned(), "by_time"),
        (
            r#""kinds": [9999], "sort": "arrived_ms""#.to_owned(),
            "arrival",
        ),
    ] {
        let f = filter(&format!(r#"{{{fields}, "limit": 7}}"#));
        let is_arrival = plan == "arrival";
        let mut after = None;
        for _ in 0..3 {
            let page = q
                .events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await
                .unwrap();
            let doc = valid("events", &page);
            let envelope = [
                "format",
                "items",
                "skipped_kinds",
                "untagged_kinds",
                "restricted_kinds",
                "missing",
                "marks_to",
                "until",
                "read_to",
                "next",
                "plan",
                "cost",
                "as_of_ms",
                "links",
            ];
            let mut envelope = set(envelope);
            if fields.contains("ids") || fields.contains("coordinates") {
                envelope.extend(["not_found", "restricted"]);
                assert_eq!(doc["not_found"], serde_json::json!([]), "{fields}");
                assert_eq!(doc["restricted"], serde_json::json!([]), "{fields}");
            }
            if is_arrival {
                envelope.insert("behind_ms");
            }
            assert_eq!(keys(&doc), envelope, "{fields}");
            // a page that finds nothing can read nothing: the estimate says so
            let has_rows = doc["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            assert!(
                !has_rows || doc["cost"]["rows"].as_u64() > Some(0),
                "{fields}: {doc}"
            );
            assert_eq!(doc["format"], "bigbrotr.events/1");
            assert_eq!(doc["plan"], plan, "{fields}");
            assert_eq!(doc["skipped_kinds"], serde_json::json!([]));
            assert_eq!(doc["restricted_kinds"], serde_json::json!([]));
            assert_eq!(doc["missing"], serde_json::json!({}));
            for item in doc["items"].as_array().unwrap() {
                let mut names = set(["event", "level", "marks"]);
                if is_arrival {
                    names.insert("arrived_ms");
                }
                assert_eq!(keys(item), names, "{fields}");
            }
            after = next_of(&page);
            assert!(after.is_some() || !is_arrival, "{fields}");
            let last = page.items.iter().flatten().last();
            let read_to = last.filter(|_| after.is_some() && !is_arrival);
            assert_eq!(
                page.read_to,
                read_to.map(|i| i.event.created_at),
                "{fields}"
            );
            if after.is_none() {
                break;
            }
        }
        let doc = valid("count", &q.count(&f, None, ANSWER).await.unwrap());
        let of_count = [
            "format",
            "count",
            "basis",
            "coverage",
            "cite",
            "skipped_kinds",
            "untagged_kinds",
            "restricted_kinds",
            "missing",
            "plan",
            "cost",
            "as_of_ms",
            "links",
        ];
        assert_eq!(keys(&doc), set(of_count), "{fields}");
        assert_eq!(doc["format"], "bigbrotr.count/1");
        // a count has no order: the path is that of the other fields
        let plan = if is_arrival { "by_time" } else { plan };
        assert_eq!(doc["plan"], plan, "{fields}");
        let is_locator = ["by_author", "tags", "by_time"].contains(&plan);
        let basis = if is_locator {
            "locator"
        } else {
            "distinct_ids"
        };
        assert_eq!(doc["basis"], basis, "{fields}");
    }
}

// Property: a page and a count name the kinds of the filter that the installation stores at `skip`; when every one is,
// they answer null and say why, and read no table, by `created_at` and by arrival. Source of truth: docs/spec/api.md
// #res-events (`skipped_kinds`) and the policy written here.
#[tokio::test]
async fn skipped_kinds() {
    let db = database().await;
    let at = format!("{T0} + number");
    let author = format!("unhex('{A1}')");
    bodies(&db, "k", 5, ["1", &author, &at, "[]"]).await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &E0.to_string(), "1").await;
    // an ephemeral kind is `skip` with no rule
    let kinds = [(Selector::Kind(Kind(4)), Level::Skip)];
    let q = query_storing(&db, KindPolicy::new(&kinds, Level::Full).unwrap()).await;
    for sort in ["created_at", "arrived_ms"] {
        let f = filter(&format!(r#"{{"kinds": [1, 4, 20001], "sort": "{sort}"}}"#));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(page.skipped_kinds, [4, 20001]);
        assert_eq!((ids_of(&page).len(), page.missing.0.len()), (5, 0));
        let count = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(
            (count.count, count.skipped_kinds),
            (Some(5), vec![4, 20001])
        );

        let f = filter(&format!(r#"{{"kinds": [4, 20001], "sort": "{sort}"}}"#));
        let reads = Reads::from_now(&db).await;
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        let count = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(reads.statements(&db).await, 0);
        let missing = |field: &str| vec![(field.to_owned(), MissingWord::NotCollected)];
        assert_eq!((&page.items, &page.page.next), (&None, &None));
        assert_eq!(page.missing.0, missing("items"));
        assert_eq!((count.count, count.missing.0), (None, missing("count")));
        assert_eq!(page.skipped_kinds, [4, 20001]);
        valid("events", &page);
    }
}

// Property: a filter by a tag names the kinds of it whose stored events can have lost the tag, each kind on its own, and
// for a filter with no kind each stored one. With one of them the events that are found stand, and with nothing found
// there is no number and no list but the word, never 0. A tag that `meta` keeps, a kind that keeps its tags and a
// filter with no such tag have their answer. Source of truth: docs/spec/data.md#levels (`meta` keeps `d` of an
// addressable kind), docs/spec/statistics.md#untagged, the rows written here.
#[tokio::test]
async fn a_tag_that_a_kind_can_have_lost() {
    let db = database().await;
    let at = format!("{T0} + number");
    let author = format!("unhex('{A1}')");
    for (salt, kind, tags) in [
        ("r", "7", "[]"),
        ("n", "1", "[['p', 'x']]"),
        ("a", "30023", "[['d', 'x']]"),
        // stored before the kind went down to `meta`
        ("s", "6", "[['p', 'x']]"),
    ] {
        bodies(&db, salt, 2, [kind, &author, &at, tags]).await;
    }
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &E0.to_string(), "1").await;
    let meta = [6, 7, 30023].map(|kind| (Selector::Kind(Kind(kind)), Level::Meta));
    let kinds = [&meta[..], &[(Selector::Kind(Kind(4)), Level::Skip)]].concat();
    let q = query_storing(&db, KindPolicy::new(&kinds, Level::Full).unwrap()).await;
    // a coordinate is of one kind, which is at `full`
    let of_an_address = format!(r##"{{"coordinates": ["30000:{A1}:x"], "#p": ["y"]}}"##);
    for (f, found, untagged) in [
        (r##"{"kinds": [7], "#p": ["x"]}"##, None, json!([7])),
        (r##"{"kinds": [4, 7], "#p": ["x"]}"##, None, json!([7])),
        (
            r##"{"kinds": [30023], "#d": ["x"], "#t": ["x"]}"##,
            None,
            json!([30023]),
        ),
        (r##"{"kinds": [6], "#p": ["x"]}"##, Some(2), json!([6])),
        (r##"{"kinds": [30023], "#d": ["x"]}"##, Some(2), json!([])),
        (r##"{"kinds": [1, 7], "#p": ["x"]}"##, Some(2), json!([7])),
        (r##"{"kinds": [1, 7], "#p": ["y"]}"##, None, json!([7])),
        (r##"{"kinds": [1], "#p": ["y"]}"##, Some(0), json!([])),
        (r#"{"kinds": [7]}"#, Some(2), json!([])),
        (r##"{"#p": ["x"]}"##, Some(4), json!([[6, 7], 30023])),
        (r##"{"#p": ["y"]}"##, None, json!([[6, 7], 30023])),
        (r##"{"#d": ["x"]}"##, Some(2), json!([[6, 7]])),
        (&of_an_address, Some(0), json!([])),
    ] {
        by_a_tag(&q, f, found, untagged).await;
    }
    // with one level for every kind that the file does not name; an ephemeral one stays at `skip`
    let meta = [(Selector::Kind(Kind(7)), Level::Meta)];
    for (default, untagged) in [
        (Level::Skip, json!([7])),
        (Level::Meta, json!([[0, 19_999], [30_000, 65_535]])),
    ] {
        let q = query_storing(&db, KindPolicy::new(&meta, default).unwrap()).await;
        by_a_tag(&q, r##"{"#p": ["y"]}"##, None, untagged).await;
    }
    // what a period left without its tags, with the kind at `full` now
    let meta = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                (1, 'all', '{\"default\":\"full\",\"7\":\"meta\"}', 0), (100, 'all', '{\"default\":\"full\"}', 0)";
    run(&db, meta).await;
    let full = query_storing(&db, KindPolicy::all(Level::Full)).await;
    let of_kind = r##"{"kinds": [7], "#p": ["y"]}"##;
    by_a_tag(&full, of_kind, None, json!([7])).await;
    by_a_tag(&full, r##"{"#p": ["y"]}"##, None, json!([7])).await;
    // `skip` is of the events that never came: those that came before are stored without their tags
    let skip = [(Selector::Kind(Kind(7)), Level::Skip)];
    let skip = query_storing(&db, KindPolicy::new(&skip, Level::Full).unwrap()).await;
    by_a_tag(&skip, r##"{"#p": ["y"]}"##, None, json!([7])).await;
    // also of a day long after the period: its author can have written any date
    let later = r##"{"kinds": [7], "#p": ["y"], "since": 9000000}"##;
    by_a_tag(&full, later, None, json!([7])).await;
    let refetch = "INSERT INTO job (name, state, started, ended, checkpoint) \
                   VALUES ('refetch:7', 'done', to_timestamp(200), to_timestamp(300), '{\"end\":{\"left\":{}}}')";
    db.postgres().batch_execute(refetch).await.unwrap();
    by_a_tag(&full, of_kind, Some(0), json!([])).await;
    // nothing of the filter makes the look at the periods shorter
    let no_time = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let refused = full.count(&filter(of_kind), None, no_time).await;
    let (_, fix) = too_broad(&refused.unwrap_err());
    assert_eq!(fix, ["send the same request again", "use SQL for scans"]);
}

/// The page and the count of `f`: `found` events, or the word for `None`, with the kinds `untagged`.
async fn by_a_tag(q: &Query, f: &str, found: Option<usize>, untagged: Value) {
    let word = found.is_none().then_some(MissingWord::NotMeasured);
    let of = |missing: &Missing, field: &str| {
        let mut words = missing.0.iter();
        words.find(|(path, _)| path == field).map(|(_, word)| *word)
    };
    let page = q.events(&filter(f), Newest::OfAnyDate, None, ANSWER).await;
    let page = page.unwrap();
    assert_eq!(page.items.as_ref().map(Vec::len), found, "{f}");
    assert_eq!(of(&page.missing, "items"), word, "{f}");
    assert_eq!(valid("events", &page)["untagged_kinds"], untagged, "{f}");
    let count = q.count(&filter(f), None, ANSWER).await.unwrap();
    assert_eq!(count.count, found.map(|n| u64::try_from(n).unwrap()), "{f}");
    assert_eq!(of(&count.missing, "count"), word, "{f}");
    let is_least = count.cite.as_ref().is_some_and(|c| c.contains("at least"));
    assert_eq!(is_least, found.is_some() && untagged != json!([]), "{f}");
    assert_eq!(valid("count", &count)["untagged_kinds"], untagged, "{f}");
}

// Property: a caller with no token is not told of a restricted kind that a filter without kinds leaves out: neither its
// name nor a word for it. Source of truth: docs/spec/security.md#public-mode, the levels written here.
#[tokio::test]
async fn a_lost_tag_of_a_restricted_kind() {
    let db = database().await;
    let (author, at) = (format!("unhex('{A1}')"), format!("{T0} + number"));
    bodies(&db, "n", 1, ["1", &author, &at, "[['p', 'x']]"]).await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &E0.to_string(), "1").await;
    let meta = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                (1, 'all', '{\"default\":\"full\",\"4\":\"meta\"}', 0), (100, 'all', '{\"default\":\"full\"}', 0)";
    run(&db, meta).await;
    let f = r##"{"#p": ["y"]}"##;
    by_a_tag(&query(&db).await, f, None, json!([4])).await;
    by_a_tag(&anonymous(&db).await, f, Some(0), json!([])).await;
}

// Property: a page of a filter with `ids` or `coordinates` lists in `not_found` those with no stored event, in the order
// of the request, and no other: not one that a field of the filter drops, that is on another page, or that arrives later
// in the walk. An id with the locator prefix of a stored one is not stored, and an address whose only version is from the
// future has no current one. A `limit` over 500 is refused. Source of truth: docs/spec/api.md#pagination, and the rows
// written here.
#[tokio::test]
async fn not_found_and_limit() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    bodies(&db, "n", 3, ["1", &author, &at, "[]"]).await;
    bodies(&db, "a", 1, ["30023", &author, &at, "[['d', 'a']]"]).await;
    // It arrived when it was made: with no sighting its arrival is the end of INS, over a day before T0.
    run(
        &db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind \
             FROM events WHERE kind = 30023"
        ),
    )
    .await;
    // no arrival is within a day of it
    let future = format!("{T0} + 400 * 86400");
    bodies(&db, "f", 1, ["30023", &author, &future, "[['d', 'f']]"]).await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &format!("{E0} + created_at % 3"), "1").await;
    let q = query(&db).await;
    let notes = ids_of(
        &q.events(
            &filter(r#"{"kinds": [1]}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap(),
    );
    let twin = format!("{}{}", &notes[0][..16], "0".repeat(48));
    let (unknown, a) = ("ab".repeat(32), &notes[2]);
    let ids = format!(r#""ids": ["{unknown}", "{}", "{twin}", "{a}"]"#, notes[0]);
    let of = |d: &str| format!("30023:{A1}:{d}");
    let coordinates = format!(
        r#""coordinates": ["{}", "{}", "{}"]"#,
        of("z"),
        of("a"),
        of("f")
    );
    let absent = [unknown.clone(), twin.clone()];
    let both = [&absent[..], &[of("z"), of("f")]].concat();
    for (fields, want) in [
        (ids.clone(), &absent[..]),
        // of the first two notes one is stored; the kind drops it, and it is still stored
        (format!(r#"{ids}, "kinds": [7]"#), &absent),
        (format!(r#"{ids}, "limit": 0"#), &absent),
        (coordinates.clone(), &both[2..]),
        (format!(r#"{coordinates}, "limit": 0"#), &both[2..]),
        (format!(r#"{ids}, {coordinates}"#), &both),
        (format!(r#"{ids}, "sort": "arrived_ms""#), &absent),
        (
            format!(r#"{ids}, {coordinates}, "sort": "arrived_ms""#),
            &both,
        ),
    ] {
        let page = q
            .events(
                &filter(&format!("{{{fields}}}")),
                Newest::OfAnyDate,
                None,
                ANSWER,
            )
            .await;
        let page = page.unwrap();
        assert_eq!(page.not_found.as_deref(), Some(want), "{fields}");
        valid("events", &page);
    }
    // each page of a walk says the same
    for sort in ["created_at", "arrived_ms"] {
        let f = filter(&format!(r#"{{{ids}, "limit": 1, "sort": "{sort}"}}"#));
        let (mut after, mut got) = (None, Vec::new());
        for _ in 0..4 {
            let page = q
                .events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await
                .unwrap();
            assert_eq!(page.not_found.as_deref(), Some(&absent[..]), "{sort}");
            got.extend(ids_of(&page));
            after = next_of(&page);
            if after.is_none() {
                break;
            }
        }
        got.sort();
        let mut asked = vec![notes[0].clone(), a.clone()];
        asked.sort();
        assert_eq!(got, asked, "{sort}");
    }
    let none = q
        .events(
            &filter(r#"{"kinds": [1]}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await;
    assert_eq!(none.unwrap().not_found, None);
    let over = Filter::parse(br#"{"limit": 501}"#, 0)
        .unwrap_err()
        .problem();
    assert_eq!((over.status, &*over.errors[0].field), (400, "limit"));
}

// Property: page 2 of `since=24h`, asked one hour later with the cursor of page 1, has the window of page 1: the event
// that the span leaves by then is on it, and the walk gives each event of the first window once; the same filter with
// no cursor has the window of its own hour. Source of truth: docs/spec/api.md#pagination ("All pages of a walk have one
// window"), and the four events written here.
#[tokio::test]
async fn one_window() {
    let db = database().await;
    let now_ms = i64::try_from(T0 + 86_400).unwrap() * 1_000;
    // at the start of the window, 30 min and 90 min after it, and a second before it
    let at = format!("{T0} + [-1, 0, 1800, 5400][number + 1]");
    bodies(&db, "w", 4, ["1", &format!("unhex('{A1}')"), &at, "[]"]).await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let asked = |hours: i64| {
        let json = br#"{"kinds": [1], "since": "24h", "limit": 2}"#;
        Filter::parse(json, now_ms + hours * 3_600_000).unwrap()
    };
    let first = q
        .events(&asked(0), Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    let after = next_of(&first).unwrap();
    let second = q
        .events(&asked(1), Newest::OfAnyDate, Some(&after), ANSWER)
        .await
        .unwrap();
    assert_eq!(next_of(&second), None);
    let walked = [ids_of(&first), ids_of(&second)].concat();
    let window = format!("created_at >= {T0}");
    assert_eq!(walked, direct(&db, &window).await);
    assert_eq!(walked.len(), 3);
    let later = q
        .events(&asked(1), Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&later), walked[..1]);
}

// Property: a list with no `until` ends at the end of the minute that is 15 minutes after its request, and says so in
// `until`; asked again in that minute it is the same document. The next page, asked an hour later, has the end of the
// first one. A caller who asks for events of any date gets every one, and so does a filter that starts after the end, that
// names its events, or that follows the arrivals; an `until` of the filter is the end that the document has. A walk that
// began with no end goes on so, also when its `since` is no longer after the end of a list. A count has each event of its
// filter. Source of truth: docs/spec/api.md#newest, a clock given here, and the dates of the five events, one of them a
// number of seconds that no calendar writes.
#[tokio::test]
async fn newest_ends_after_the_request() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    // 10:07:30 of the day of T0; the list of then ends at 10:22:59
    let day = T0 / 86_400 * 86_400;
    let at = day + 10 * 3_600 + 7 * 60 + 30;
    let end = day + 10 * 3_600 + 22 * 60 + 59;
    let dates = [at - 60, at, end, end + 1, 1 << 60];
    let created = dates.map(|t| t.to_string()).join(", ");
    let created = format!("[{created}][number + 1]");
    bodies(&db, "n", 5, ["1", &author, &created, "[]"]).await;
    arrive(&db, &E0.to_string(), "1").await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let ms = |s: u64| i64::try_from(s * 1_000).unwrap();
    let asked = async |json: &str, now_s: u64, after: Option<&Cursor>| {
        let newest = Newest::ToNow(ms(now_s));
        q.events(&filter(json), newest, after, ANSWER)
            .await
            .unwrap()
    };
    let dated = |page: &EventsDoc| -> Vec<u64> {
        let items = page.items.iter().flatten();
        items.map(|item| item.event.created_at).collect()
    };

    let page = asked("{}", at, None).await;
    assert_eq!(
        (dated(&page), page.until),
        (vec![end, at, at - 60], Some(end))
    );
    valid("events", &page);
    let first = asked(r#"{"limit": 2}"#, at, None).await;
    let mut again = asked(r#"{"limit": 2}"#, at + 29, None).await;
    again.page.cost = first.page.cost;
    assert_eq!(first, again);
    let next = next_of(&first);
    // an event of a minute later is new by then, and on no page of this walk
    let last = asked(r#"{"limit": 2}"#, at + 3_600, next.as_ref()).await;
    assert_eq!((dated(&last), last.until), (vec![at - 60], Some(end)));
    assert_eq!(next_of(&last), None);

    let every = q
        .events(&filter("{}"), Newest::OfAnyDate, None, ANSWER)
        .await;
    let every = every.unwrap();
    let all: Vec<u64> = dates.iter().rev().copied().collect();
    assert_eq!((dated(&every), every.until), (all.clone(), None));
    let since = end + 1;
    let ids: Vec<String> = ids_of(&every)
        .iter()
        .map(|id| format!("\"{id}\""))
        .collect();
    let ids = format!(r#"{{"ids": [{}]}}"#, ids.join(", "));
    for json in [&ids, r#"{"sort": "arrived_ms", "arrived_since": 0}"#] {
        let page = asked(json, at, None).await;
        assert_eq!((dated(&page).len(), page.until), (5, None), "{json}");
    }
    let own = asked(&format!(r#"{{"until": {since}}}"#), at, None).await;
    assert_eq!((dated(&own), own.until), (all[1..].to_vec(), Some(since)));

    let later = format!(r#"{{"since": {since}, "limit": 1}}"#);
    let first = asked(&later, at, None).await;
    assert_eq!((dated(&first), first.until), (all[..1].to_vec(), None));
    let last = asked(&later, at + 3_600, next_of(&first).as_ref()).await;
    assert_eq!((dated(&last), last.until), (vec![since], None));

    let count = q.count(&filter("{}"), None, ANSWER).await.unwrap();
    assert_eq!(count.count, Some(5));
}

/// The id of the event `n` of `marks_of_items`; that of an even one ends with a zero byte.
fn id(n: u8) -> String {
    format!("{n:02x}{}{:02x}", "5a".repeat(30), n % 2)
}

/// The marks of each item of a page, by the number of its event: `d` deletion requested, `e` expired, `v` vanish
/// requested, `r` replaced.
fn marks_of(page: &EventsDoc) -> BTreeMap<u8, String> {
    let letters = |m: &Marks| {
        let all = [
            (m.deletion_requested.unwrap(), 'd'),
            (m.expired.unwrap(), 'e'),
            (m.vanish_requested.unwrap(), 'v'),
            (m.replaced, 'r'),
        ];
        all.iter().filter(|m| m.0).map(|m| m.1).collect()
    };
    let items = page.items.as_ref().unwrap();
    items
        .iter()
        .map(|i| {
            let n = u8::from_str_radix(&i.event.id[..2], 16).unwrap();
            assert_eq!(i.event.id, id(n));
            (n, letters(&i.marks))
        })
        .collect()
}

// Property: each item has the marks that the rules give it, the same by `created_at` and by arrival, and stays on the
// page. Source of truth: the table of docs/spec/data.md#current-state, applied by hand to the requests, the winners
// and the `expiration` tags below; `deletion` and `current` hold what the statistics job writes for them.
#[tokio::test]
async fn marks_of_items() {
    let db = database().await;
    let long = "x".repeat(300);
    let other = format!("{}y", "x".repeat(299));
    let soon = now() + 86_400;
    let d = |d: &str| format!("[['d', '{d}']]");
    let until = |t: &str| format!("[['expiration', '{t}']]");
    // the event, its kind, author, created_at and tags, and the marks it has
    let events: Vec<(u8, u16, &str, u64, String, &str)> = vec![
        // `e` requests: of the author, with an id that ends with a zero byte or not, at any time; of another author
        (2, 1, A1, T0, "[]".to_owned(), "d"),
        (3, 1, A1, T0, "[]".to_owned(), "d"),
        (4, 1, A1, T0, "[]".to_owned(), ""),
        // a request to delete a request, also one to vanish, has no effect
        (5, 5, A1, T0, "[]".to_owned(), ""),
        (6, 62, A1, T0, "[]".to_owned(), ""),
        // `a` requests: at the time of the version, before it, of another author, of a replaceable kind
        (10, 30023, A1, T0, d("a"), "d"),
        (11, 30023, A1, T0 + 1, d("a"), ""),
        (12, 30023, A1, T0, d("b"), ""),
        (13, 10002, A1, T0, "[]".to_owned(), "d"),
        // a `d` longer than a statement holds whole, and another one with the same start
        (14, 30023, A1, T0, d(&long), "dr"),
        (15, 30023, A1, T0, d(&other), ""),
        // no `d` is the `d` ''
        (16, 30023, A1, T0, "[]".to_owned(), "r"),
        // winners: a newer one, the event itself, at the same second a lower and a higher id
        (20, 0, A1, T0, "[]".to_owned(), "r"),
        (21, 0, A1, T0 + 5, "[]".to_owned(), ""),
        (22, 3, A1, T0, "[]".to_owned(), "r"),
        (23, 10003, A1, T0, "[]".to_owned(), ""),
        // newer than the winner of the last closed day
        (24, 10004, A1, T0 + 9, "[]".to_owned(), ""),
        // `expiration`: past, now to come, the first of two, 0, a sign, no number, over 64 bits, at level meta
        (30, 1, A1, T0, until("1600000000"), "e"),
        (31, 1, A1, T0, until(&soon.to_string()), ""),
        (
            32,
            1,
            A1,
            T0,
            format!("[['expiration', '{soon}'], ['expiration', '5']]"),
            "",
        ),
        (33, 1, A1, T0, until("0"), ""),
        (34, 1, A1, T0, until("-5"), ""),
        (35, 1, A1, T0, until("soon"), ""),
        (36, 1, A1, T0, until("99999999999999999999999"), ""),
        (37, 1, A1, T0, "[['expiration']]".to_owned(), ""),
        (39, 1, A1, T0, until("+1600000000"), ""),
        (38, 1, A1, T0, until("5"), "e"),
        // the vanish request of A2 for all relays: at its time, after it, with a deletion too
        (40, 1, A2, T0, "[]".to_owned(), "v"),
        (41, 1, A2, T0 + 1, "[]".to_owned(), ""),
        (42, 5, A2, T0 - 9, "[]".to_owned(), "v"),
        (43, 1, A2, T0 - 9, until("7"), "dev"),
    ];
    for (n, kind, author, at, tags, _) in &events {
        let level = if *n == 38 { "meta" } else { "full" };
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
                 ({kind}, unhex('{author}'), {at}, unhex('{}'), unhex(repeat('00', 64)), {tags}, 'x', 1, '{level}', \
                 {INS})",
                id(*n)
            ),
        )
        .await;
    }
    let e = |n: u8, of: &str| format!("('e', unhex('{}'), unhex('{of}'), '', {})", id(n), T0 - 50);
    let a = |target: &str, of: &str| format!("('a', '{target}', unhex('{of}'), '', {T0})");
    let v = |of: &str, scope: &str, at: u64| {
        format!("('v', unhex('{of}'), unhex('{of}'), '{scope}', {at})")
    };
    let requests = [
        e(2, A1),
        e(3, A1),
        e(4, A2),
        e(5, A1),
        e(6, A1),
        e(42, A2),
        e(43, A2),
        a(&format!("30023:{A1}:a"), A1),
        a(&format!("30023:{A1}:b"), A2),
        a(&format!("10002:{A1}:"), A1),
        a(&format!("30023:{A1}:{long}"), A1),
        v(A2, "", T0),
        // a request for some relays, and one for none, mark nothing here
        v(A1, "wss://r1.example.com", T0 + 100),
        v(A1, "none", T0 + 100),
    ];
    run(
        &db,
        &format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES {}",
            requests.join(", ")
        ),
    )
    .await;
    let w = |kind: u16, d: &str, at: u64, id: &str| {
        format!("({kind}, unhex('{A1}'), '{d}', ({at}, bitNot(unhex('{id}'))), 2)")
    };
    let winners = [
        w(30023, &long, T0 + 1, &id(99)),
        w(30023, &other, T0, &id(15)),
        w(30023, "", T0 + 1, &id(99)),
        w(0, "", T0 + 5, &id(21)),
        w(3, "", T0, &id(1)),
        w(10003, "", T0, &id(23)),
        w(10004, "", T0 + 8, &id(99)),
    ];
    run(
        &db,
        &format!("INSERT INTO current VALUES {}", winners.join(", ")),
    )
    .await;
    // an older row of a winner that the engine did not merge yet
    run(
        &db,
        &format!("INSERT INTO current VALUES {}", w(3, "", T0 - 7, &id(98))),
    )
    .await;
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &E0.to_string(), "1").await;
    let q = query(&db).await;
    let expected: BTreeMap<u8, String> = events
        .iter()
        .map(|(n, .., marks)| (*n, (*marks).to_owned()))
        .collect();
    for sort in ["created_at", "arrived_ms"] {
        let f = filter(&format!(r#"{{"sort": "{sort}"}}"#));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(marks_of(&page), expected, "{sort}");
        // one item at a time: the marks do not depend on the page
        let one = filter(&format!(
            r#"{{"ids": ["{}"], "sort": "{sort}", "limit": 1}}"#,
            id(43)
        ));
        let page = q
            .events(&one, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap();
        assert_eq!(marks_of(&page), BTreeMap::from([(43, "dev".to_owned())]));
    }
}

// Property: an item whose requests are not known has `null` for their marks, never false, and the page names the reason:
// before the first closed day of the job, while `deletion` is built again and where the item arrived after the last day,
// where the installation stores no request of the kind, and where a period of it stored them with no tags, at `meta`; a
// request that is found marks its event all the same. A page with no item has
// no reason. Source of truth: docs/spec/data.md#current-state ("Levels"), docs/spec/config.md#change-level and
// docs/spec/api.md#conventions ("Missing words").
#[tokio::test]
async fn marks_not_known() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    bodies(&db, "u", 2, ["1", &author, &format!("{T0} + number"), "[]"]).await;
    run(
        &db,
        &format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', unhex(hex(id)), pubkey, '', {T0} FROM events WHERE created_at = {T0}"
        ),
    )
    .await;
    rebuild(&db, &ALL).await;
    arrive(&db, &E0.to_string(), "1").await;
    let (deletion, vanish) = (
        "items.marks.deletion_requested",
        "items.marks.vanish_requested",
    );
    let skip = async |kind: u16| {
        let kinds = KindPolicy::new(&[(Selector::Kind(Kind(kind)), Level::Skip)], Level::Full);
        query_storing(&db, kinds.unwrap()).await
    };
    // the marks of the newer event, then those of the one with a request
    let check = async |q: &Query,
                       marks: [(Option<bool>, Option<bool>); 2],
                       missing: &[(&str, MissingWord)]| {
        let missing: Vec<_> = missing.iter().map(|(f, w)| ((*f).to_owned(), *w)).collect();
        for sort in ["created_at", "arrived_ms"] {
            let f = filter(&format!(r#"{{"sort": "{sort}"}}"#));
            let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
            let mut items = page.items.unwrap();
            items.sort_by_key(|i| std::cmp::Reverse(i.event.created_at));
            let of = |i: &EventItem| (i.marks.deletion_requested, i.marks.vanish_requested);
            assert_eq!(items.iter().map(of).collect::<Vec<_>>(), marks, "{sort}");
            assert_eq!(page.missing.0, missing, "{sort}");
        }
        let empty = q
            .events(
                &filter(r#"{"kinds": [9]}"#),
                Newest::OfAnyDate,
                None,
                ANSWER,
            )
            .await
            .unwrap();
        assert_eq!((empty.items, empty.missing.0), (Some(vec![]), vec![]));
    };
    let word = MissingWord::NotYet;
    let not_yet = [(deletion, word), (vanish, word)];
    let q = query(&db).await;
    let marks_to = async || {
        let all = filter("{}");
        let page = q.events(&all, Newest::OfAnyDate, None, ANSWER).await;
        page.unwrap().marks_to
    };
    let one_found = [(None, None), (Some(true), None)];
    check(&q, one_found, &not_yet).await;
    assert_eq!(marks_to().await, None);

    done(&db, "deletion", INS - 1, "ok").await;
    check(&q, one_found, &not_yet).await;
    assert_eq!(marks_to().await.as_deref(), Some("2026-11-29"));

    done(&db, "deletion", INS, "ok").await;
    assert_eq!(marks_to().await.as_deref(), Some("2026-11-30"));
    let no = Some(false);
    check(&q, [(no, no), (Some(true), no)], &[]).await;
    done(&db, "deletion", INS, "rebuilding").await;
    check(&q, one_found, &not_yet).await;
    assert_eq!(marks_to().await, None);
    done(&db, "deletion", INS, "ok").await;
    let word = MissingWord::NotCollected;
    check(
        &skip(5).await,
        [(None, no), (Some(true), no)],
        &[(deletion, word)],
    )
    .await;
    check(
        &skip(62).await,
        [(no, None), (Some(true), None)],
        &[(vanish, word)],
    )
    .await;

    for levels in [r#"{"5":"meta","default":"full"}"#, r#"{"default":"full"}"#] {
        run(
            &db,
            &format!("INSERT INTO config_log (at, provenance, levels) VALUES (now64(3), 'all', '{levels}')"),
        )
        .await;
    }
    let word = MissingWord::NotMeasured;
    check(&q, [(None, no), (Some(true), no)], &[(deletion, word)]).await;
}

// Property: the marks of a page are read inside its budget. Where those of its items do not fit, a page ends after
// the first items whose marks do, by arrival and by `created_at`, and the walk gives every item once with its marks.
// Source of truth: the deletion requests
// written here, one for every second event, and `system.query_log`, as admin.
#[tokio::test]
async fn marks_inside_the_budget() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    bodies(&db, "m", 400, ["1", &author, &at, "[]"]).await;
    // a request for each second event among 800,000 others: about 780 granules of 1,024 rows, one for each event
    // (`hex` keeps the zero bytes at the end of an id, which a cast to `String` drops)
    for sql in [
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', unhex(hex(id)), pubkey, '', {T0} FROM events WHERE created_at % 2 = 0"
        ),
        "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', SHA256(toString(number)), SHA256('a'), '', 5 FROM numbers(800000)"
            .to_owned(),
    ] {
        run(&db, &sql).await;
    }
    done(&db, "deletion", INS, "ok").await;
    rebuild(&db, &ALL).await;
    arrive(&db, &format!("{E0} + created_at % 2"), "1").await;
    merge(&db, &["events", "by_arrival", "by_time", "deletion"]).await;
    let q = query(&db).await;
    let max = 60_000;
    let is_marked = |page: &EventsDoc| {
        page.items
            .iter()
            .flatten()
            .all(|i| i.marks.deletion_requested == Some(i.event.created_at % 2 == 0))
    };

    let f = filter(r#"{"sort": "arrived_ms", "limit": 100}"#);
    let (mut got, mut after) = (Vec::new(), None);
    loop {
        let reads = Reads::from_now(&db).await;
        let page = q
            .events(&f, Newest::OfAnyDate, after.as_ref(), budget(max))
            .await
            .unwrap();
        let next = next_of(&page);
        let of_page = ids_of(&page);
        assert!(of_page.len() < 100, "{}", of_page.len());
        assert!(is_marked(&page));
        let reads = reads.so_far(&db).await;
        assert!(rows(&reads) <= max, "{reads:?}");
        got.extend(of_page);
        if next == after {
            break;
        }
        after = next;
    }
    let expected: Vec<String> = db
        .clickhouse()
        .query("SELECT lower(hex(id)) FROM events ORDER BY created_at % 2, id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(got, expected);

    let f = filter(r#"{"kinds": [1], "limit": 100}"#);
    let (mut got, mut after) = (Vec::new(), None);
    loop {
        let reads = Reads::from_now(&db).await;
        let page = q
            .events(&f, Newest::OfAnyDate, after.as_ref(), budget(max))
            .await
            .unwrap();
        let of_page = ids_of(&page);
        assert!((1..100).contains(&of_page.len()), "{}", of_page.len());
        assert!(is_marked(&page));
        let reads = reads.so_far(&db).await;
        assert!(rows(&reads) <= max, "{reads:?}");
        got.extend(of_page);
        after = next_of(&page);
        if after.is_none() {
            break;
        }
    }
    assert_eq!(got, direct(&db, "1").await);
}

mod events {
    use super::*;

    /// The sightings of the event `id` by relay and method, from the view.
    async fn of_view(db: &TempDb, id: &str) -> Vec<(String, String, i64)> {
        let sql = format!(
            "SELECT relay, method, toUnixTimestamp64Milli(min(first_seen)) AS ms \
             FROM bb_sightings_of(id = '{id}') GROUP BY relay, method ORDER BY ms, relay, method"
        );
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    }

    fn of_item(item: &EventItem) -> Option<Vec<(String, String, i64)>> {
        let seen = item.relays.as_ref().unwrap().as_ref()?;
        let row = |s: &SeenOn| {
            (
                s.relay.clone(),
                s.method.as_str().to_owned(),
                s.first_seen_ms,
            )
        };
        Some(seen.iter().map(row).collect())
    }

    // Property: with `with=relays` each item of a page, by `created_at` and by arrival, has the sightings that
    // `bb.sightings_of` gives for its id, one per relay and method: the addresses of one relay, the accesses and the
    // import runs are one row with the first time, and an event with no sighting has an empty list. An event that
    // arrived on a day with provenance `off` has `null` and the page says `not_recorded`; one with a sighting of that day
    // is recorded. Without `with` no item has the key, and the page is the same. Source of truth: the view, and the rows
    // written here.
    #[tokio::test]
    async fn with_relays_equals_sightings() {
        let db = database().await;
        let author = format!("unhex('{A1}')");
        bodies(
            &db,
            "w",
            12,
            ["1", &author, &format!("{T0} + number"), "[]"],
        )
        .await;
        let off = i64::from(INS + 2) * 86_400_000;
        for sql in [
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
             (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test'), \
             (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test'), \
             (3, 'wss://r1.example.com/other', 'clearnet', 1, now64(3), 'test')"
                .to_owned(),
            "INSERT INTO relay_canon VALUES (3, 1, 1, now64(3), 'alias-test')".to_owned(),
            format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
            // two more arrive on a day without provenance
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, {author}, {T0} + 100 + number, SHA256(concat('off', toString(number))), \
                 unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS} + 2 FROM numbers(2)"
            ),
            format!(
                "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                 (fromUnixTimestamp64Milli(1), 'all', '{{\"default\":\"full\"}}', 0), \
                 (fromUnixTimestamp64Milli({off} + 5), 'off', '{{\"default\":\"full\"}}', 0)"
            ),
        ] {
            run(&db, &sql).await;
        }
        let sighted = |relay: u8, method: &str, src: u8, ms: u32, ins: i32, cond: &str| {
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT created_at, id, {relay}, '{method}', {src}, \
                 fromUnixTimestamp64Milli(toInt64(created_at) * 1000 + {ms}), {ins}, kind FROM events WHERE {cond}"
            )
        };
        for sql in [
            // three addresses and accesses of one relay, two methods, an import, and the twelfth event on none
            sighted(1, "live", 0, 50, INS, &format!("created_at < {T0} + 11")),
            sighted(3, "live", 0, 20, INS, &format!("created_at < {T0} + 4")),
            sighted(
                1,
                "live_auth",
                0,
                10,
                INS,
                &format!("created_at < {T0} + 2"),
            ),
            sighted(1, "req", 0, 70, INS, &format!("created_at < {T0} + 6")),
            sighted(2, "import", 4, 5, INS, &format!("created_at < {T0} + 3")),
            sighted(2, "neg", 0, 5, INS + 1, &format!("created_at < {T0} + 3")),
            // on the day without provenance: an import says nothing of this installation, a sighting of it does
            sighted(
                2,
                "import",
                4,
                9,
                INS + 2,
                &format!("created_at = {T0} + 100"),
            ),
            sighted(
                2,
                "live",
                0,
                9,
                INS + 2,
                &format!("created_at = {T0} + 101"),
            ),
        ] {
            run(&db, &sql).await;
        }
        // E0 is on the day INS + 3
        done(&db, "deletion", INS + 3, "ok").await;
        rebuild(&db, &ALL).await;
        rebuild_day(&db, &ALL, INS + 2).await;
        arrive(&db, &format!("{E0} + created_at % 3"), "1").await;
        let mut viewed = BTreeMap::new();
        for id in direct(&db, "1").await {
            let seen = of_view(&db, &id).await;
            viewed.insert(id, seen);
        }
        let q = query(&db).await;
        for json in [
            r#"{"kinds": [1], "limit": 100, "with": ["relays"]}"#,
            r#"{"sort": "arrived_ms", "limit": 100, "with": ["relays"]}"#,
        ] {
            let page = q
                .events(&filter(json), Newest::OfAnyDate, None, ANSWER)
                .await
                .unwrap();
            let doc = valid("events", &page);
            let items = page.items.as_ref().unwrap();
            assert_eq!(items.len(), 14, "{json}");
            for item in items {
                let of = viewed[&item.event.id].clone();
                let want = (item.event.created_at != T0 + 100).then_some(of);
                assert_eq!(of_item(item), want, "{json} {}", item.event.created_at);
            }
            let first = items.iter().find(|i| i.event.created_at == T0).unwrap();
            let at = |ms: i64| i64::try_from(T0).unwrap() * 1000 + ms;
            let row = |relay: &str, method: &str, ms: i64| {
                (
                    format!("wss://{relay}.example.com"),
                    method.to_owned(),
                    at(ms),
                )
            };
            assert_eq!(
                of_item(first).unwrap(),
                [
                    row("r2", "import", 5),
                    row("r2", "neg", 5),
                    row("r1", "live", 10),
                    row("r1", "req", 70)
                ]
            );
            let none = items.iter().find(|i| i.event.created_at == T0 + 11);
            assert_eq!(of_item(none.unwrap()), Some(Vec::new()));
            assert_eq!(
                doc["missing"],
                serde_json::json!({"items.relays": "not_recorded"})
            );

            let without = Filter {
                with_relays: false,
                ..filter(json)
            };
            let mut page = page;
            page.missing = Default::default();
            for item in page.items.iter_mut().flatten() {
                item.relays = None;
            }
            let mut plain = q
                .events(&without, Newest::OfAnyDate, None, ANSWER)
                .await
                .unwrap();
            plain.page.cost = page.page.cost;
            assert_ne!(plain.page.links, page.page.links, "{json}");
            plain.page.links = page.page.links.clone();
            assert_eq!(plain, page, "{json}");
        }
    }

    // Property: a page has at most 10,000 sightings, or one event alone, however many it has; the pages of a walk by
    // `created_at` and by arrival have each event once, in order, with all of its own. Source of truth:
    // docs/spec/api.md#page-bytes, and the sightings written here: 4,000 relays saw each event, but the third, which
    // 6,000 saw by two methods, and the sixth, which none did.
    #[tokio::test]
    async fn page_ends_at_its_sightings() {
        let db = database().await;
        let author = format!("unhex('{A1}')");
        let at = format!("{T0} - number");
        bodies(&db, "s", 8, ["1", &author, &at, "[]"]).await;
        run(
            &db,
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
             SELECT number, concat('wss://r', toString(number), '.example.com'), 'clearnet', number, now64(3), 'test' \
             FROM numbers(1, 6000)",
        )
        .await;
        for (method, of) in [
            (
                "live",
                format!("n <= if(created_at = {T0} - 2, 6000, 4000) AND created_at != {T0} - 5"),
            ),
            ("req", format!("created_at = {T0} - 2")),
        ] {
            run(
                &db,
                &format!(
                    "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                     SELECT created_at, id, n, '{method}', 0, \
                     fromUnixTimestamp64Milli(toInt64(created_at) * 1000 + n), {INS}, kind \
                     FROM events CROSS JOIN (SELECT number AS n FROM numbers(1, 6000)) AS r WHERE {of}"
                ),
            )
            .await;
        }
        rebuild(&db, &ALL).await;
        arrive(&db, &format!("{E0} + {T0} - created_at"), "1").await;
        let q = query(&db).await;
        let ids = direct(&db, "1").await;
        let sizes = [4_000, 4_000, 12_000, 4_000, 4_000, 0, 4_000, 4_000];
        for json in [
            r#"{"kinds": [1], "limit": 100, "with": ["relays"]}"#,
            r#"{"sort": "arrived_ms", "limit": 100, "with": ["relays"]}"#,
            // the first batch by arrival is not the whole page
            r#"{"sort": "arrived_ms", "limit": 3, "with": ["relays"]}"#,
        ] {
            let f = filter(json);
            let (mut found, mut pages, mut after) = (Vec::new(), Vec::new(), None);
            loop {
                let page = q
                    .events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                    .await
                    .unwrap();
                let items = page.items.as_ref().unwrap();
                let of_page: Vec<usize> = items.iter().map(|i| of_item(i).unwrap().len()).collect();
                assert!(
                    of_page.iter().sum::<usize>() <= 10_000 || of_page.len() == 1,
                    "{json}: {of_page:?}"
                );
                let of = items.iter().map(|item| item.event.id.clone());
                found.extend(of.zip(of_page.clone()));
                let next = next_of(&page);
                if next.is_none() || next == after {
                    break;
                }
                pages.push(of_page.len());
                after = next;
            }
            let want: Vec<(String, usize)> = ids.iter().cloned().zip(sizes).collect();
            assert_eq!(found, want, "{json}");
            assert_eq!(pages[..2], [2, 1], "{json}");
        }
    }

    // Property: a page with the sightings stays inside its budget: where they do not fit, it ends after the first items
    // whose sightings do, and the walk gives every event once with its own. Source of truth: the sightings written here,
    // one relay for each event by its `created_at`, and `system.query_log`, as admin.
    #[tokio::test]
    async fn relays_inside_the_budget() {
        let db = database().await;
        let author = format!("unhex('{A1}')");
        bodies(
            &db,
            "b",
            200,
            ["1", &author, &format!("{T0} + number"), "[]"],
        )
        .await;
        for sql in [
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) SELECT \
             number + 1, concat('wss://r', toString(number), '.example.com'), 'clearnet', 1, now64(3), 'test' \
             FROM numbers(7)"
                .to_owned(),
            // 4,000 rows of other events in each second: one granule for each event of the page, 204,800 rows for 100
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT {T0} + number % 200, SHA256(toString(number)), 1, 'live', 0, now64(3), {INS}, 1 FROM numbers(800000)"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT created_at, id, created_at % 7 + 1, 'live', 0, now64(3), {INS}, kind FROM events"
            ),
        ] {
            run(&db, &sql).await;
        }
        done(&db, "deletion", INS, "ok").await;
        rebuild(&db, &ALL).await;
        merge(&db, &["events", "by_time", "sightings"]).await;
        let q = query(&db).await;
        let max = 100_000;
        let f = filter(r#"{"kinds": [1], "limit": 100, "with": ["relays"]}"#);
        let (mut got, mut after, mut is_cut) = (Vec::new(), None, false);
        loop {
            let reads = Reads::from_now(&db).await;
            let page = q
                .events(&f, Newest::OfAnyDate, after.as_ref(), budget(max))
                .await
                .unwrap();
            let reads = reads.so_far(&db).await;
            assert!(rows(&reads) <= max, "{reads:?}");
            for item in page.items.iter().flatten() {
                let relay = format!("wss://r{}.example.com", item.event.created_at % 7);
                let seen = of_item(item).unwrap();
                assert_eq!(seen.iter().map(|s| &s.0).collect::<Vec<_>>(), [&relay]);
            }
            is_cut |= page.items.as_ref().is_some_and(|i| i.len() < 100);
            got.extend(ids_of(&page));
            after = next_of(&page);
            if after.is_none() {
                break;
            }
        }
        assert!(is_cut);
        assert_eq!(got, direct(&db, "1").await);
    }
}
