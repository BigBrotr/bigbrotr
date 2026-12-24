//! The counts of the query core on the engines of compose.yaml (docs/spec/api.md#counts). Every expected number is a
//! direct query over `events`, never a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::doc::{CountBasis, CountGroup, GroupBy};
use bigbrotr_query::{KindsSoFar, ReadError};
use bigbrotr_store::pg::rows::marked_day;
use bigbrotr_store::testkit::TempDb;
use common::fixture::{A2, A4, Ev, fixture, insert_events};
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, bodies, budget, by, counted, database, direct, done, filter,
    query, rebuild, run, too_broad,
};

const DAY: u64 = 86_400;
/// 2026-11-01 00:00:00 UTC.
const NOV: u64 = 1_793_491_200;

/// `[start or kind, count]` of each group of a count.
fn groups(items: Option<Vec<CountGroup>>) -> Vec<(Option<String>, u64)> {
    let of = |group| match group {
        CountGroup::Day(day) => (day.start, day.count),
        CountGroup::Kind(kind) => (Some(kind.kind.to_string()), kind.count),
    };
    items.unwrap().into_iter().map(of).collect()
}

/// The groups of a direct query over `events`, by the SQL `key` over its columns; `''` is no date.
async fn direct_groups(db: &TempDb, key: &str, cond: &str) -> Vec<(Option<String>, u64)> {
    let rows: Vec<(String, u64)> = db
        .clickhouse()
        .query(&format!(
            "SELECT {key} AS g, uniqExact(id) FROM events FINAL WHERE {cond} GROUP BY g ORDER BY min(({key} = '', \
             created_at))"
        ))
        .fetch_all()
        .await
        .unwrap();
    let date = |g: String| (!g.is_empty()).then_some(g);
    rows.into_iter().map(|(g, n)| (date(g), n)).collect()
}

// Property: the count of each kind of filter that the locators hold reads no body and equals the number of the bodies:
// a body stored twice and one stored at two levels count once, an event with two asked values of a tag once, a replaced
// version and a deleted event as any other, and two events of one second whose ids share the bytes of a locator once.
// While a locator still has the rows of events that a prune removed (its rebuild is queued), the bodies are counted.
// Source of truth: a direct query over `events FINAL`, and `system.query_log` of the engine for the tables that were
// read.
#[tokio::test]
async fn locator_equals_bodies() {
    let db = fixture().await;
    let q = query(&db).await;
    let has = |name: &str, value: &str| {
        format!("arrayExists(t -> length(t) >= 2 AND t[1] = '{name}' AND t[2] IN ({value}), tags)")
    };
    let cases = [
        ("{}".to_owned(), "1".to_owned(), None, CountBasis::Locator),
        (
            r#"{"kinds": [1, 0]}"#.to_owned(),
            "kind IN (1, 0)".to_owned(),
            None,
            CountBasis::Locator,
        ),
        (
            format!(r#"{{"authors": ["{A1}"]}}"#),
            by(A1),
            None,
            CountBasis::Locator,
        ),
        (
            format!(r#"{{"authors": ["{A1}", "{A4}"], "since": {}}}"#, T0 + 4),
            format!("({} OR {}) AND created_at >= {}", by(A1), by(A4), T0 + 4),
            None,
            CountBasis::Locator,
        ),
        (
            format!(r#"{{"authors": ["{A2}"], "kinds": [1]}}"#),
            format!("{} AND kind = 1", by(A2)),
            None,
            CountBasis::DistinctIds,
        ),
        (
            r##"{"#t": ["nostr", "bitcoin"]}"##.to_owned(),
            has("t", "'nostr', 'bitcoin'"),
            None,
            CountBasis::Locator,
        ),
        (
            r##"{"#t": ["nostr"], "#T": ["Up"]}"##.to_owned(),
            format!("{} AND {}", has("t", "'nostr'"), has("T", "'Up'")),
            None,
            CountBasis::Locator,
        ),
        (
            format!(r##"{{"authors": ["{A1}"], "#t": ["nostr"]}}"##),
            format!("{} AND {}", by(A1), has("t", "'nostr'")),
            None,
            CountBasis::Locator,
        ),
        (
            r#"{"relay": "wss://r1.example.com", "kinds": [1, 7]}"#.to_owned(),
            "kind IN (1, 7)".to_owned(),
            Some("1, 3"),
            CountBasis::DistinctIds,
        ),
        (
            format!(r#"{{"relay": "wss://r2.example.com", "authors": ["{A1}"]}}"#),
            by(A1),
            Some("2"),
            CountBasis::Locator,
        ),
        (
            r##"{"relay": "wss://r1.example.com", "#t": ["nostr"]}"##.to_owned(),
            has("t", "'nostr'"),
            Some("1, 3"),
            CountBasis::Locator,
        ),
    ];
    let log = Reads::from_now(&db).await;
    for (json, cond, relays, basis) in &cases {
        let doc = q.count(&filter(json), None, ANSWER).await.unwrap();
        assert_eq!(
            (doc.count, doc.basis),
            (counted(&db, cond, *relays, *basis).await, *basis),
            "{json}: {}",
            doc.plan
        );
        assert!(doc.count > Some(0), "{json}");
        assert_eq!((doc.by, doc.items), (None, None), "{json}");
    }
    let reads = log.so_far(&db).await;
    let of_bodies = reads
        .iter()
        .filter(|r| r.sql.contains("e.content") || r.reads("id_index"));
    assert_eq!(of_bodies.count(), 0, "{reads:?}");

    // a prune took the events of A1, and maintain has not rebuilt the locators yet
    run(
        &db,
        &format!("DELETE FROM events WHERE pubkey = unhex('{A1}')"),
    )
    .await;
    let queue = "INSERT INTO job (name, state, args) VALUES ('rebuild:tags', 'queued', '{}')";
    db.postgres().batch_execute(queue).await.unwrap();
    let tags = filter(r##"{"#t": ["nostr"]}"##);
    let doc = q.count(&tags, None, ANSWER).await.unwrap();
    assert_eq!(
        (doc.count, doc.basis),
        (
            counted(&db, &has("t", "'nostr'"), None, CountBasis::DistinctIds).await,
            CountBasis::DistinctIds
        )
    );
    rebuild(&db, &ALL).await;
}

// Property: the groups of a count are those of its events, the oldest first or by kind, and add up to the number: UTC
// days, months, kinds; an event dated after the year 9999 is in the last group, which has no date. The bodies give the
// same groups as the locators. A count with more groups than a document holds is refused, and says what gives fewer.
// Source of truth: a direct query over `events FINAL` with the calendar of the engine.
#[tokio::test]
async fn by_day_month_kind() {
    let db = database().await;
    // 3,000 events of 100 days, 10 kinds, each stored in two parts
    let row = [
        "number % 10",
        "SHA256(toString(number % 7))",
        "1793491200 + number * 2880",
        "[]",
    ];
    for _ in 0..2 {
        bodies(&db, "a", 3_000, row).await;
    }
    // one event a day for 6,000 days from 1970 on, and two dated after the year 9999
    bodies(
        &db,
        "b",
        6_000,
        ["40", "SHA256('b')", "number * 86400", "[]"],
    )
    .await;
    let late = "253402300800 + number * 1000000000000";
    bodies(&db, "c", 2, ["3", "SHA256('c')", late, "[]"]).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;

    let date = "if(created_at >= 253402300800, '', toString(toDate32(toDateTime64(created_at, 0, 'UTC'))))";
    let month = "if(created_at >= 253402300800, '', \
                 toString(toStartOfMonth(toDate32(toDateTime64(created_at, 0, 'UTC')))))";
    let recent = format!(r#"{{"kinds": [0, 1, 2, 3], "since": {NOV}}}"#);
    let of_recent = format!("kind < 4 AND created_at >= {NOV}");
    let ids = direct(&db, "kind = 2").await;
    let of_ids = format!(r#"{{"ids": ["{}"]}}"#, ids.join(r#"", ""#));
    for (json, cond) in [(recent.as_str(), of_recent.as_str()), (&of_ids, "kind = 2")] {
        for (by, key) in [
            (GroupBy::Day, date),
            (GroupBy::Month, month),
            (GroupBy::Kind, "toString(kind)"),
        ] {
            let expected = match by {
                GroupBy::Kind => {
                    let of = direct_groups(&db, key, cond).await.into_iter();
                    let of: BTreeMap<Option<String>, u64> = of.collect();
                    of.into_iter().collect()
                }
                _ => direct_groups(&db, key, cond).await,
            };
            let doc = q.count(&filter(json), Some(by), ANSWER).await.unwrap();
            assert_eq!(doc.by, Some(by));
            let of = groups(doc.items);
            assert_eq!(of, expected, "{by:?}");
            assert_eq!(doc.count, Some(of.iter().map(|(_, n)| n).sum()), "{by:?}");
        }
    }

    let days = filter(r#"{"kinds": [40]}"#);
    let err = q
        .count(&days, Some(GroupBy::Day), ANSWER)
        .await
        .unwrap_err();
    assert_eq!(
        too_broad(&err),
        (None, vec!["by=month, or narrow since/until".to_owned()])
    );
    let doc = q.count(&days, Some(GroupBy::Month), ANSWER).await.unwrap();
    assert_eq!((doc.count, groups(doc.items).len()), (Some(6_000), 198));
}

// Property: a count of whole days of kinds that does not fit the budget comes from `kind_day`, with its last insert day
// and its cut, by day, by month, by kind and in one number, and leaves out what arrived after that day; a filter with a
// part of a day, or with another field, is refused and says the `since` that fits. Source of truth:
// docs/spec/api.md#counts, and the rows of the table by hand.
#[tokio::test]
async fn whole_days_from_the_statistics() {
    let db = database().await;
    // 60,000 events of two days, and the table of the statistics job: other numbers, which show who answers
    bodies(
        &db,
        "a",
        60_000,
        ["1", "SHA256('a')", "1793491200 + number * 2", "[]"],
    )
    .await;
    rebuild(&db, &ALL).await;
    let day = NOV / DAY;
    let rows = [
        (day, 1, INS, 40),
        (day, 7, INS, 2),
        (day + 31, 1, INS, 5),
        (day, 1, INS + 1, 900),
    ];
    let rows = rows.map(|(day, kind, ins, n)| format!("(toDate({day}), {kind}, {ins}, {n}, 0, 0)"));
    run(
        &db,
        &format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    let q = query(&db).await;
    let small = budget(20_000);
    let of_days = filter(&format!(r#"{{"kinds": [1], "since": {NOV}}}"#));
    // no insert day is closed yet
    let refused = q.count(&of_days, None, small).await.unwrap_err().problem();
    let fits = refused.fits.unwrap().unwrap();
    assert!(fits.since > NOV, "{fits:?}");

    done(&db, "kind_day", INS, "ok").await;
    let doc = q.count(&of_days, None, small).await.unwrap();
    assert_eq!((doc.count, doc.basis), (Some(45), CountBasis::Statistics));
    assert_eq!(doc.plan, "kind_day");
    assert_eq!(doc.complete_to.as_deref(), Some("2026-11-28"));
    assert_eq!(doc.cut.unwrap().as_of, "2026-11-28");
    let (nov, dec) = (Some("2026-11-01".to_owned()), Some("2026-12-02".to_owned()));
    for (by, expected) in [
        (GroupBy::Day, vec![(nov.clone(), 40), (dec, 5)]),
        (
            GroupBy::Month,
            vec![(nov, 40), (Some("2026-12-01".to_owned()), 5)],
        ),
        (GroupBy::Kind, vec![(Some("1".to_owned()), 45)]),
    ] {
        let doc = q.count(&of_days, Some(by), small).await.unwrap();
        assert_eq!(groups(doc.items), expected, "{by:?}");
    }
    // inside the budget the record answers
    let doc = q.count(&of_days, None, ANSWER).await.unwrap();
    assert_eq!(
        (doc.count, doc.basis, doc.cut),
        (Some(60_000), CountBasis::Locator, None)
    );
    for json in [
        format!(r#"{{"kinds": [1], "since": {}}}"#, NOV + 1),
        format!(r#"{{"kinds": [1], "until": {}}}"#, NOV + 3 * DAY),
    ] {
        let refused = q.count(&filter(&json), None, small).await.unwrap_err();
        let fits = refused.problem().fits.unwrap();
        assert!(fits.unwrap().since > NOV, "{json}: {fits:?}");
    }
}

// Property: a count of a tag among so many authors that no second of their rows fits the memory of one query is still
// exact, from the bodies, as the page of the same filter. Source of truth: the 200 events written here.
#[tokio::test]
async fn authors_over_the_memory_of_a_query() {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES by_author").await;
    let author = "SHA256(toString(number % 500))";
    let row = ["1", author, "1790000000 + number", "[['t', 'x']]"];
    bodies(&db, "a", 200, row).await;
    rebuild(&db, &ALL).await;
    // what the 500 wrote else: 3 parts with 2 granules of each, so a second of them is estimated at about 1.5 M rows
    for part in 0..3 {
        run(
            &db,
            &format!(
                "INSERT INTO by_author SELECT substring({author}, 1, 8), 1780000000 + number * 40 + {part}, 1, \
                 substring(SHA256(toString(number * 3 + {part})), 1, 8) FROM numbers(1024000) \
                 SETTINGS max_insert_threads = 1, max_memory_usage = 1000000000"
            ),
        )
        .await;
    }
    let authors: Vec<String> = db
        .clickhouse()
        .query("SELECT lower(hex(SHA256(toString(number)))) FROM numbers(500)")
        .fetch_all()
        .await
        .unwrap();
    let json = format!(
        r##"{{"authors": ["{}"], "#t": ["x"]}}"##,
        authors.join(r#"", ""#)
    );
    let doc = query(&db).await.count(&filter(&json), None, ANSWER).await;
    let doc = doc.unwrap();
    assert_eq!((doc.count, doc.basis), (Some(200), CountBasis::DistinctIds));
}

// Property (`count_to`): the number of a list for a person is the exact count of the filter while it is below the bound,
// and the bound for a filter with more, for each kind of path: the time alone, a kind, an author, a tag, a relay, ids. Its
// list of the newest events and the one of the later events share no event and leave none out. Source of truth: the count
// of `/v1/events/count`, whose tests state it by the bodies.
#[tokio::test]
async fn a_bounded_count_equals_the_count() {
    let db = fixture().await;
    let q = query(&db).await;
    let mut whole = 0;
    for json in [
        "{}".to_owned(),
        r#"{"kinds": [1, 0]}"#.to_owned(),
        format!(r#"{{"authors": ["{A1}"]}}"#),
        format!(r#"{{"authors": ["{A1}"], "kinds": [1]}}"#),
        r##"{"#t": ["nostr"]}"##.to_owned(),
        r#"{"relay": "wss://r1.example.com"}"#.to_owned(),
        format!(r#"{{"ids": ["{}"]}}"#, "00".repeat(32)),
        r#"{"kinds": [65535]}"#.to_owned(),
    ] {
        let f = filter(&json);
        let n = q.count(&f, None, ANSWER).await.unwrap().count.unwrap();
        for most in [n + 1, n.max(1), (n / 2).max(1)] {
            let found = q.count_to(&f, most, ANSWER).await.unwrap();
            assert_eq!(found, Some(n.min(most)), "{json} {most}");
        }
        // the two lists of a page: up to an instant, and after it
        let end = T0 + 4;
        let (mut newest, later) = (f.clone(), f.after(end));
        newest.until = Some(end);
        let of = async |f| q.count_to(f, n + 1, ANSWER).await.unwrap().unwrap();
        assert_eq!(of(&newest).await + of(&later).await, n, "{json}");
        whole = whole.max(n);
    }
    assert!(whole > 10, "{whole}");
    // a caller without a token: the number of the events that it gets, and none for kinds of which it gets no event
    let hidden = Ev {
        id: "4e".repeat(32),
        pubkey: A1,
        kind: 1059,
        created_at: T0 + 1,
        level: "full",
        tags: vec![],
    };
    run(&db, &insert_events(&[hidden])).await;
    rebuild(&db, &ALL).await;
    let visitor = common::anonymous(&db).await;
    for (json, less) in [
        ("{}", 1),
        (r#"{"kinds": [1, 1059]}"#, 1),
        (r#"{"kinds": [1]}"#, 0),
    ] {
        let f = filter(json);
        let n = q.count(&f, None, ANSWER).await.unwrap().count.unwrap();
        let seen = visitor.count_to(&f, n, ANSWER).await.unwrap();
        assert_eq!(seen, Some(n - less), "{json}");
    }
    let of_hidden = filter(r#"{"kinds": [1059, 4]}"#);
    let seen = visitor.count_to(&of_hidden, 9, ANSWER).await.unwrap();
    assert_eq!(seen, None);
}

// Property (`largest_kinds`): the largest kinds of a small record are its counts; those of a large one come from the
// index within a budget that no count fits, in the same order, and within a tenth of the counts. No state of a locator
// changes them. Source of truth: a direct query over `events`.
#[tokio::test]
async fn the_largest_kinds() {
    let db = database().await;
    let q = query(&db).await;
    assert_eq!(q.largest_kinds(3, ANSWER).await.unwrap().kinds, []);
    let insert = |from: u32, n: u32, kind: &str| {
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, unhex('{A1}'), {T0} + number, unhex(leftPad(lower(hex(number)), 64, '0')), \
                    unhex(repeat('00', 64)), [], '', 0, 'full', {INS} FROM numbers({from}, {n})"
        )
    };
    run(
        &db,
        &insert(0, 60, "multiIf(number < 30, 7, number < 50, 1, 0)"),
    )
    .await;
    rebuild(&db, &ALL).await;
    let few = q.largest_kinds(2, ANSWER).await.unwrap();
    let of =
        |k: &KindsSoFar| -> Vec<(u16, u64)> { k.kinds.iter().map(|k| (k.kind, k.count)).collect() };
    assert_eq!((of(&few), few.is_about), (vec![(7, 30), (1, 20)], false));
    // a locator that waits for its repair, as each does on the first day, takes no number away
    for locator in ALL {
        marked_day::mark(db.postgres(), locator, INS, SystemTime::now())
            .await
            .unwrap();
    }
    let counted = q.count(&filter("{}"), Some(GroupBy::Kind), ANSWER).await;
    let waits = matches!(counted, Err(ReadError::IndexIncomplete { .. }));
    assert!(waits, "{counted:?}");
    assert_eq!(q.largest_kinds(2, ANSWER).await.unwrap(), few);

    run(&db, &insert(100, 100_000, "if(number % 10 < 7, 1, 7)")).await;
    rebuild(&db, &ALL).await;
    let many = q.largest_kinds(2, budget(10_000)).await.unwrap();
    assert!(many.is_about, "{many:?}");
    let direct = "SELECT kind, count() AS n FROM events GROUP BY kind ORDER BY n DESC LIMIT 2";
    let direct: Vec<(u16, u64)> = db.clickhouse().query(direct).fetch_all().await.unwrap();
    for ((kind, about), (wanted, n)) in of(&many).into_iter().zip(direct) {
        assert_eq!(kind, wanted, "{many:?}");
        assert!(about.abs_diff(n) * 10 <= n, "{kind}: {about} for {n}");
    }
    // a visitor of the home reads the same index with the user that has no settings of its own
    let visitor = common::anonymous(&db).await;
    let seen = visitor.largest_kinds(2, budget(10_000)).await.unwrap();
    let kinds = |k: &KindsSoFar| k.kinds.iter().map(|k| k.kind).collect::<Vec<_>>();
    assert!(seen.is_about, "{seen:?}");
    assert_eq!(kinds(&seen), kinds(&many));
    // it hears of no hidden kind, by the count and by the index, also when most events are of one
    run(&db, &insert(200_000, 100_000, "1059")).await;
    rebuild(&db, &ALL).await;
    for budget in [ANSWER, budget(10_000)] {
        let seen = visitor.largest_kinds(3, budget).await.unwrap();
        assert_eq!(kinds(&seen), [1, 7, 0], "{seen:?}");
        let all = q.largest_kinds(1, budget).await.unwrap();
        assert_eq!(kinds(&all), [1059], "{all:?}");
    }
}
