//! The documents of the query core on the engines of compose.yaml: the page and the count of every read path, the four
//! marks of an item, and the kinds that the installation never stores (docs/spec/api.md#res-events, #counts).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "../../bigbrotr/tests/common/schema.rs"]
mod schema;

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{DOCUMENTS, EventItem, EventsDoc, Marks, MissingWord};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::{Filter, Query};
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, arrive, bodies, budget, database, direct, done, filter,
    ids_of, merge, next_of, now, query, query_storing, rebuild, rows, run,
};
use serde_json::Value;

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
    let id = ids_of(&q.events(&newest, None, ANSWER).await.unwrap())[0].clone();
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
            let page = q.events(&f, after.as_ref(), ANSWER).await.unwrap();
            let doc = valid("events", &page);
            let envelope = [
                "format",
                "items",
                "skipped_kinds",
                "missing",
                "read_to",
                "next",
                "plan",
                "as_of_ms",
            ];
            let mut envelope = set(envelope);
            if fields.contains("ids") || fields.contains("coordinates") {
                envelope.insert("not_found");
                assert_eq!(doc["not_found"], serde_json::json!([]), "{fields}");
            }
            assert_eq!(keys(&doc), envelope, "{fields}");
            assert_eq!(doc["format"], "bigbrotr.events/1");
            assert_eq!(doc["plan"], plan, "{fields}");
            assert_eq!(doc["skipped_kinds"], serde_json::json!([]));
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
            "skipped_kinds",
            "missing",
            "plan",
            "as_of_ms",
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
        let page = q.events(&f, None, ANSWER).await.unwrap();
        assert_eq!(page.skipped_kinds, [4, 20001]);
        assert_eq!((ids_of(&page).len(), page.missing.0.len()), (5, 0));
        let count = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(
            (count.count, count.skipped_kinds),
            (Some(5), vec![4, 20001])
        );

        let f = filter(&format!(r#"{{"kinds": [4, 20001], "sort": "{sort}"}}"#));
        let reads = Reads::from_now(&db).await;
        let page = q.events(&f, None, ANSWER).await.unwrap();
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
        &q.events(&filter(r#"{"kinds": [1]}"#), None, ANSWER)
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
            .events(&filter(&format!("{{{fields}}}")), None, ANSWER)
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
            let page = q.events(&f, after.as_ref(), ANSWER).await.unwrap();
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
    let none = q.events(&filter(r#"{"kinds": [1]}"#), None, ANSWER).await;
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
    let first = q.events(&asked(0), None, ANSWER).await.unwrap();
    let after = next_of(&first).unwrap();
    let second = q.events(&asked(1), Some(&after), ANSWER).await.unwrap();
    assert_eq!(next_of(&second), None);
    let walked = [ids_of(&first), ids_of(&second)].concat();
    let window = format!("created_at >= {T0}");
    assert_eq!(walked, direct(&db, &window).await);
    assert_eq!(walked.len(), 3);
    let later = q.events(&asked(1), None, ANSWER).await.unwrap();
    assert_eq!(ids_of(&later), walked[..1]);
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
        // a request to delete a request has no effect
        (5, 5, A1, T0, "[]".to_owned(), ""),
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
        let page = q.events(&f, None, ANSWER).await.unwrap();
        assert_eq!(marks_of(&page), expected, "{sort}");
        // one item at a time: the marks do not depend on the page
        let one = filter(&format!(
            r#"{{"ids": ["{}"], "sort": "{sort}", "limit": 1}}"#,
            id(43)
        ));
        let page = q.events(&one, None, ANSWER).await.unwrap();
        assert_eq!(marks_of(&page), BTreeMap::from([(43, "dev".to_owned())]));
    }
}

// Property: an item whose requests are not known has `null` for their marks, never false, and the page names the reason:
// before the first closed day of the job, where the installation stores no request of the kind, and where a period of it
// stored them with no tags, at `meta`; a request that it has from before still marks its event. A page with no item has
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
            let page = q.events(&f, None, ANSWER).await.unwrap();
            let mut items = page.items.unwrap();
            items.sort_by_key(|i| std::cmp::Reverse(i.event.created_at));
            let of = |i: &EventItem| (i.marks.deletion_requested, i.marks.vanish_requested);
            assert_eq!(items.iter().map(of).collect::<Vec<_>>(), marks, "{sort}");
            assert_eq!(page.missing.0, missing, "{sort}");
        }
        let empty = q
            .events(&filter(r#"{"kinds": [9]}"#), None, ANSWER)
            .await
            .unwrap();
        assert_eq!((empty.items, empty.missing.0), (Some(vec![]), vec![]));
    };
    let word = MissingWord::NotMeasured;
    let q = query(&db).await;
    check(&q, [(None, None); 2], &[(deletion, word), (vanish, word)]).await;

    done(&db, "deletion", INS, "ok").await;
    let no = Some(false);
    check(&q, [(no, no), (Some(true), no)], &[]).await;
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
    // a request for each second event among 800,000 others: about 98 granules of 8,192 rows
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
    let max = 100_000;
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
        let page = q.events(&f, after.as_ref(), budget(max)).await.unwrap();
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
        let page = q.events(&f, after.as_ref(), budget(max)).await.unwrap();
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
