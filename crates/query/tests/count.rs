//! The counts of the query core on the engines of compose.yaml (docs/spec/api.md#counts). Every expected number is a
//! direct query over `events`, never a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::doc::{
    Behind, Cost, CountBasis, CountCoverage, CountDoc, CountGroup, GroupBy, MissingWord,
};
use bigbrotr_query::{Budget, KindsSoFar, LOOK, Query, ReadError, in_a_slot};
use bigbrotr_store::pg::rows::marked_day;
use bigbrotr_store::pg::rows::seen::{self, Added};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::Lane;
use common::fixture::{A2, A4, Ev, fixture, insert_events};
use common::{
    A1, ALL, ANSWER, INS, Read, Reads, T0, anonymous, arrive, bodies, budget, by, counted,
    database, direct, done, filter, merge, query, rebuild, rebuild_day, run, too_broad,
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

// Property: a count of whole days of kinds that is not the one of now and does not fit the budget comes from `kind_day`,
// with its last insert day and its cut, by day, by month, by kind and in one number, and leaves out what arrived after
// that day; a filter with a part of a day, or with another field, is refused and says the `since` that fits. Source of truth:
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
    let cite = doc.cite.unwrap();
    assert!(
        cite.contains(" · count 2026-11-01.., kinds 1 · as of insert day 2026-11-28 · "),
        "{cite}"
    );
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

/// The first epoch number of the insert day `ins`.
fn epoch(ins: i32) -> u64 {
    u64::try_from(ins).unwrap() * DAY * 1000
}

/// 6,000 events that came up to the insert day `INS`, with their `kind_day`, and 330 of the day after it with their
/// arrivals, as both lanes of collect leave them: of two months and of kind 4, and one kind and one date that `kind_day`
/// has no row of.
async fn day_and_since() -> TempDb {
    let db = database().await;
    for (salt, n, kind, from) in [
        ("a", 5_000, 1, NOV),
        ("b", 950, 7, NOV + 25 * DAY),
        ("c", 50, 4, NOV),
        ("d", 200, 1, NOV + DAY),
        ("e", 100, 7, NOV + 40 * DAY),
        ("f", 20, 4, NOV),
        ("g", 10, 30023, NOV),
    ] {
        let at = format!("{from} + number * 97");
        let kind = kind.to_string();
        bodies(
            &db,
            salt,
            n,
            [&kind, &format!("SHA256('{salt}')"), &at, "[]"],
        )
        .await;
    }
    let is_later = |salt: &str, n: u64| {
        format!("id IN (SELECT SHA256(concat('{salt}', toString(number))) FROM numbers({n}))")
    };
    let later = [
        is_later("d", 200),
        is_later("e", 100),
        is_later("f", 20),
        is_later("g", 10),
    ];
    let later = later.join(" OR ");
    run(
        &db,
        &format!(
            "INSERT INTO events SELECT * REPLACE ({INS} + 1 AS ins) FROM events WHERE {later}"
        ),
    )
    .await;
    let earlier = format!("ALTER TABLE events DELETE WHERE ins = {INS} AND ({later})");
    run(&db, &format!("{earlier} SETTINGS mutations_sync = 2")).await;
    run(
        &db,
        &format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT toDate(toUInt16(intDiv(created_at, 86400))) AS day, kind, ins, uniqExact(id), 0, 0 \
             FROM events WHERE ins = {INS} GROUP BY day, kind, ins"
        ),
    )
    .await;
    rebuild(&db, &ALL).await;
    rebuild_day(&db, &ALL, INS + 1).await;
    done(&db, "kind_day", INS, "ok").await;
    let first = epoch(INS + 1);
    arrive(
        &db,
        &format!("{} + created_at % 5", epoch(INS)),
        &format!("ins = {INS}"),
    )
    .await;
    arrive(
        &db,
        &format!("{first} + created_at % 7"),
        &format!("ins = {INS} + 1"),
    )
    .await;
    // the day of the arrivals is the newest of one lane, and the one before it of the other
    seen(&db, Lane::Live, INS, 5_000).await;
    seen(&db, Lane::Live, INS + 1, 130).await;
    seen(&db, Lane::Bulk, INS + 1, 200).await;
    seen(&db, Lane::Bulk, INS + 2, 0).await;
    db
}

/// Collect of `lane` has counted `events` new ones in an epoch of the insert day `ins`.
async fn seen(db: &TempDb, lane: Lane, ins: i32, events: u64) {
    let added = Added {
        events,
        relays: vec![1],
        ins: u16::try_from(ins).unwrap(),
        at: SystemTime::now(),
    };
    seen::add(db.postgres(), lane, &added).await.unwrap();
}

/// The date and the month of an event, as a group of a count.
const DATE: &str = "toString(toDate32(toDateTime64(created_at, 0, 'UTC')))";
const MONTH: &str = "toString(toStartOfMonth(toDate32(toDateTime64(created_at, 0, 'UTC'))))";

// Property: a count of whole days of kinds is the number of `kind_day` with the events that arrived after its last insert
// day, exact now, by day, by month and by kind too, with a kind and a date that the table has no row of; it reads no event
// and no row of `by_time`. An event of an epoch that is still open is not in it, and a reader without a token gets no
// number of a restricted kind. Source of truth: a direct query over `events`, and `system.query_log` for the tables.
#[tokio::test]
async fn days_and_what_arrived_since() {
    let db = day_and_since().await;
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    let reads = Reads::from_now(&db).await;
    let filters = [
        ("{}".to_owned(), "1".to_owned()),
        (r#"{"kinds": [1]}"#.to_owned(), "kind = 1".to_owned()),
        (
            r#"{"kinds": [30023, 7]}"#.to_owned(),
            "kind IN (7, 30023)".to_owned(),
        ),
        (r#"{"kinds": [9]}"#.to_owned(), "kind = 9".to_owned()),
        (
            format!(
                r#"{{"since": {}, "until": {}}}"#,
                NOV + DAY,
                NOV + 26 * DAY - 1
            ),
            format!(
                "created_at >= {} AND created_at < {}",
                NOV + DAY,
                NOV + 26 * DAY
            ),
        ),
    ];
    for (json, cond) in &filters {
        let f = filter(json);
        for (q, cond) in [
            (&q, cond.clone()),
            (&visitor, format!("{cond} AND kind != 4")),
        ] {
            let truth: u64 = direct_groups(&db, "''", &cond)
                .await
                .iter()
                .map(|(_, n)| n)
                .sum();
            for (by, key) in [
                (GroupBy::Day, DATE),
                (GroupBy::Month, MONTH),
                (GroupBy::Kind, "toString(kind)"),
            ] {
                let doc = q.count(&f, Some(by), ANSWER).await.unwrap();
                let mut expected = direct_groups(&db, key, &cond).await;
                if by == GroupBy::Kind {
                    expected
                        .sort_by_key(|(kind, _)| kind.as_ref().unwrap().parse::<u16>().unwrap());
                }
                assert_eq!(doc.count, Some(truth), "{json} {by:?}");
                assert_eq!(groups(doc.items), expected, "{json} {by:?}");
                assert_eq!((doc.plan.as_str(), doc.complete_to), ("kind_day", None));
            }
            // every event has a count of its own
            if json == "{}" {
                continue;
            }
            let doc = q.count(&f, None, ANSWER).await.unwrap();
            assert_eq!(
                (doc.count, doc.basis),
                (Some(truth), CountBasis::Statistics),
                "{json}"
            );
            assert_eq!(
                (doc.plan.as_str(), doc.complete_to, doc.cut),
                ("kind_day", None, None)
            );
            assert_eq!(
                q.count_days(&f, ANSWER).await.unwrap(),
                Some(truth),
                "{json}"
            );
        }
    }
    let of_events = |r: &Read| r.reads("events") || r.reads("by_time");
    let read = reads.so_far(&db).await;
    assert!(!read.is_empty() && !read.iter().any(of_events), "{read:?}");
    let hidden = filter(r#"{"kinds": [4]}"#);
    let doc = visitor.count(&hidden, None, ANSWER).await.unwrap();
    assert_eq!((doc.count, doc.restricted_kinds), (None, vec![4]));
    assert_eq!(visitor.count_days(&hidden, ANSWER).await.unwrap(), None);
    assert_eq!(
        q.count(&hidden, None, ANSWER).await.unwrap().count,
        Some(70)
    );

    // a part of a day, and a filter with another field, are counted as before
    for json in [
        format!(r#"{{"kinds": [1], "since": {}}}"#, NOV + 1),
        format!(r#"{{"kinds": [1], "authors": ["{A1}"]}}"#),
    ] {
        let f = filter(&json);
        assert_ne!(
            q.count(&f, None, ANSWER).await.unwrap().plan,
            "kind_day",
            "{json}"
        );
        assert_eq!(q.count_days(&f, ANSWER).await.unwrap(), None, "{json}");
    }

    // an epoch that is not acknowledged yet, below one that is, with more rows than those that the estimate leaves room for
    let open = epoch(INS + 1) + 100;
    bodies(&db, "h", 3, ["1", "SHA256('h')", &NOV.to_string(), "[]"]).await;
    let rows = format!(
        "INSERT INTO by_arrival SELECT {open}, substring(SHA256(concat('o', toString(number))), 1, 8), 1, {NOV}, 'aaaa' \
         FROM numbers(90000)"
    );
    run(&db, &rows).await;
    let sql = format!("INSERT INTO open_epoch (epoch, writer) VALUES ({open}, 'bulk')");
    db.postgres().batch_execute(&sql).await.unwrap();
    common::acknowledge(&db, &[open + 1]).await;
    let kind_1 = filter(r#"{"kinds": [1]}"#);
    let doc = q.count(&kind_1, None, ANSWER).await.unwrap();
    assert_eq!((doc.count, doc.plan.as_str()), (Some(5_200), "kind_day"));
}

// Property: where the arrivals since the last insert day are no proof of the events that came, the number of `kind_day` is
// never called the one of now: after an event that came again, one that both lanes counted beside it, an arrival that the
// locator lacks, and a lane that came three days further, the record answers inside its part of the budget, and else the
// table with its last day. The arrivals of an import are not read. After a prune the table still counts the events that are
// gone: the record answers, and over the budget nothing. Source of truth: docs/spec/api.md#counts, a direct query over
// `events`, and `system.query_log` for the rows that a count reads.
#[tokio::test]
async fn days_that_are_not_of_now() {
    let db = day_and_since().await;
    let q = query(&db).await;
    let f = filter(r#"{"kinds": [1]}"#);
    let truth = 5_200;
    let is_of_now = async |why: &str, of_now: bool| {
        let doc = q.count(&f, None, ANSWER).await.unwrap();
        let plan = if of_now { "kind_day" } else { "by_time" };
        assert_eq!((doc.count, doc.plan.as_str()), (Some(truth), plan), "{why}");
        let days = q.count_days(&f, ANSWER).await.unwrap();
        assert_eq!(days, of_now.then_some(truth), "{why}");
        let doc = q.count(&f, None, budget(5_000)).await.unwrap();
        let last = (!of_now).then(|| "2026-11-28".to_owned());
        let n = if of_now { truth } else { 5_000 };
        assert_eq!((doc.count, doc.complete_to), (Some(n), last), "{why}");
        assert_eq!(doc.cut.is_none(), of_now, "{why}");
    };
    is_of_now("each arrival is a new event", true).await;

    // an event of an earlier day came again, as with a richer body
    let second = epoch(INS + 1) + 50;
    arrive(&db, &second.to_string(), "id = SHA256('a0')").await;
    is_of_now("one came again", false).await;
    // and both lanes have counted one of this day: the two mistakes have the sum of the ids
    arrive(&db, &(second + 1).to_string(), "id = SHA256('d0')").await;
    seen(&db, Lane::Bulk, INS + 2, 1).await;
    is_of_now("one is counted twice", false).await;
    let remove = format!(
        "ALTER TABLE by_arrival DELETE WHERE epoch >= {second} SETTINGS mutations_sync = 2"
    );
    run(&db, &remove).await;
    is_of_now("an arrival is missing", false).await;
    let fewer = "UPDATE seen SET events_ins = events_ins - 1 WHERE lane = 'bulk'";
    db.postgres().batch_execute(fewer).await.unwrap();
    is_of_now("the count is right again", true).await;

    // an import has an arrival for each event that it brought
    let import = epoch(INS + 1) + 70;
    let brought = format!(
        "INSERT INTO by_arrival SELECT {import}, substring(SHA256(concat('i', toString(number))), 1, 8), 1, {NOV}, 'aaaa' \
         FROM numbers(90000)"
    );
    run(&db, &brought).await;
    common::acknowledge(&db, &[import]).await;
    let reads = Reads::from_now(&db).await;
    is_of_now("an import came", false).await;
    let of_arrivals = |r: &Read| r.reads("by_arrival") && !r.sql.starts_with("EXPLAIN");
    let read = reads.so_far(&db).await;
    assert!(!read.iter().any(of_arrivals), "{read:?}");
    let remove =
        format!("ALTER TABLE by_arrival DELETE WHERE epoch = {import} SETTINGS mutations_sync = 2");
    run(&db, &remove).await;
    is_of_now("no import", true).await;
    // one that wrote before midnight can have an event that collect has stored again after it
    let near = epoch(INS + 1) - 3_599_000;
    common::acknowledge_of(&db, "import:1", &[near - 2_000]).await;
    is_of_now("an import before the last hour of the day", true).await;
    common::acknowledge_of(&db, "import:1", &[near]).await;
    is_of_now("an import in the last hour of the day", false).await;
    let none = format!("DELETE FROM batch WHERE epoch = {near}");
    db.postgres().batch_execute(&none).await.unwrap();
    seen(&db, Lane::Bulk, INS + 3, 0).await;
    is_of_now(
        "the row of a lane tells two days, and three have passed",
        false,
    )
    .await;

    // a prune took 1,000 events: they are in the table still
    for (table, id, n) in [("events", "id", 32), ("by_time", "id8", 8)] {
        let gone = format!(
            "ALTER TABLE {table} DELETE WHERE {id} IN \
             (SELECT toFixedString(substring(SHA256(concat('a', toString(number))), 1, {n}), {n}) FROM numbers(1000)) \
             SETTINGS mutations_sync = 2"
        );
        run(&db, &gone).await;
    }
    run(
        &db,
        "INSERT INTO prune_log VALUES (1, now64(3), 'months', '[202001]', ['events'], 'done', 3, 1, now64(3))",
    )
    .await;
    let doc = q.count(&f, None, ANSWER).await.unwrap();
    assert_eq!((doc.count, doc.plan.as_str()), (Some(4_200), "by_time"));
    assert_eq!(q.count_days(&f, ANSWER).await.unwrap(), None);
    let refused = q.count(&f, None, budget(3_000)).await.unwrap_err();
    let refused = refused.problem();
    assert_eq!(refused.kind, "/docs/problems#query-too-broad");
    // and the refusal names a range that is counted (`problem::fits_passes`)
    let fits = refused.fits.unwrap().unwrap().since;
    let f = filter(&format!(r#"{{"kinds": [1], "since": {fits}}}"#));
    let doc = q.count(&f, None, budget(3_000)).await.unwrap();
    assert!(doc.count.is_some_and(|n| n < 4_200), "{fits}: {doc:?}");
}

// Property: the bodies of a writer that stopped before the acknowledgement are stored and in no number, so with them the
// number of `kind_day` and the arrivals is not the one of now: while the number of the block stands open, after it is
// freed, and when collect goes on. An epoch of collect that is open now is only not counted yet. Source of truth: a direct
// query over `events`, docs/spec/data.md#import ("A block is an epoch": the arrivals first), and docs/spec/api.md#counts.
#[tokio::test]
async fn a_block_that_nobody_acknowledged() {
    let db = day_and_since().await;
    let q = query(&db).await;
    let f = filter(r#"{"kinds": [1]}"#);
    let pg = async |sql: String| db.postgres().batch_execute(&sql).await.unwrap();
    // above every acknowledged epoch: collect stopped on the same day, before the import
    let block = epoch(INS + 1) + 200;
    bodies(
        &db,
        "stopped",
        300,
        ["1", "SHA256('s')", &NOV.to_string(), "[]"],
    )
    .await;
    let arrived = format!(
        "INSERT INTO by_arrival SELECT {block}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
         FROM events WHERE pubkey = SHA256('s')"
    );
    run(&db, &arrived).await;
    let open = |writer: &str| {
        format!("INSERT INTO open_epoch (epoch, writer) VALUES ({block}, '{writer}')")
    };
    let freed = "DELETE FROM open_epoch".to_owned();
    assert_eq!(direct(&db, "kind = 1").await.len(), 5_500);

    pg(open("live")).await;
    assert_eq!(
        q.count_days(&f, ANSWER).await.unwrap(),
        Some(5_200),
        "collect holds it open"
    );
    pg(freed.clone()).await;
    pg(open("import:1")).await;
    assert_eq!(
        q.count_days(&f, ANSWER).await.unwrap(),
        None,
        "an import holds it open"
    );
    pg(freed).await;
    assert_eq!(
        q.count_days(&f, ANSWER).await.unwrap(),
        None,
        "its number is free"
    );
    common::acknowledge(&db, &[block + 1]).await;
    assert_eq!(
        q.count_days(&f, ANSWER).await.unwrap(),
        None,
        "collect goes on"
    );
}

// Property: of a record that only imports have written the number of `kind_day` is the one of now while no import has an
// epoch after its last insert day, also with one in the last hour of that day. An import after it ends that, whatever the
// arrivals say; so does an epoch of collect that nobody has counted, also one of the day; and so does no epoch at all.
// Source of truth: docs/spec/api.md#counts, and the rows written here.
#[tokio::test]
async fn a_record_of_imports_alone() {
    let db = database().await;
    let at = format!("{NOV} + number * 97");
    bodies(&db, "a", 3_000, ["1", "SHA256('a')", &at, "[]"]).await;
    let days = "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
                SELECT toDate(toUInt16(intDiv(created_at, 86400))) AS day, kind, ins, uniqExact(id), 0, 0 \
                FROM events GROUP BY day, kind, ins";
    run(&db, days).await;
    rebuild(&db, &ALL).await;
    done(&db, "kind_day", INS, "ok").await;
    arrive(&db, &format!("{} + created_at % 5", epoch(INS)), "1").await;
    let imported = "UPDATE batch SET writer = 'import:1'";
    db.postgres().batch_execute(imported).await.unwrap();
    let q = query(&db).await;
    let f = filter(r#"{"kinds": [1]}"#);
    let is_of_now = async |why: &str, of_now: bool| {
        let days = q.count_days(&f, ANSWER).await.unwrap();
        assert_eq!(days, of_now.then_some(3_000), "{why}");
        let doc = q.count(&f, None, budget(1_000)).await.unwrap();
        let last = (!of_now).then(|| "2026-11-28".to_owned());
        assert_eq!((doc.count, doc.complete_to), (Some(3_000), last), "{why}");
        assert_eq!(doc.cut.is_none(), of_now, "{why}");
    };
    is_of_now("nothing arrived since", true).await;
    let near = epoch(INS + 1) - 1_000;
    common::acknowledge_of(&db, "import:1", &[near]).await;
    is_of_now("no collect stored an event of it again", true).await;

    // its arrivals can be gone from their window, so none of them proves nothing
    let later = epoch(INS + 1) + 70;
    common::acknowledge_of(&db, "import:2", &[later]).await;
    is_of_now("an import came after the day", false).await;
    let none = format!("DELETE FROM batch WHERE epoch = {later}");
    db.postgres().batch_execute(&none).await.unwrap();
    is_of_now("no import after it", true).await;
    common::acknowledge(&db, &[near - 1]).await;
    is_of_now("an epoch of collect that nobody has counted", false).await;
    let none = "DELETE FROM batch WHERE writer = 'live'";
    db.postgres().batch_execute(none).await.unwrap();
    is_of_now("no epoch of collect", true).await;

    // an import that stopped in its first block of the next day: its bodies are stored, and no epoch will ever say so
    let stopped = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, SHA256('a'), {NOV} + number * 97, SHA256(concat('stopped', toString(number))), \
         unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS} + 1 FROM numbers(500)"
    );
    run(&db, &stopped).await;
    let of_run = "INSERT INTO job (name, state, started) VALUES ('import:2', 'running', now())";
    db.postgres().batch_execute(of_run).await.unwrap();
    assert_eq!(direct(&db, "kind = 1").await.len(), 3_500);
    is_of_now("an import stopped inside a block", false).await;
    let set_back = "UPDATE job SET state = 'failed'";
    db.postgres().batch_execute(set_back).await.unwrap();
    is_of_now("a prune set it back to its start", false).await;
    let ended = "UPDATE job SET state = 'done', ended = now()";
    db.postgres().batch_execute(ended).await.unwrap();
    is_of_now("no import runs", true).await;

    // the same beside a collect that stopped on the day
    let none = format!("DELETE FROM batch WHERE epoch = {near}");
    db.postgres().batch_execute(&none).await.unwrap();
    common::acknowledge(&db, &[epoch(INS) + 10]).await;
    seen(&db, Lane::Live, INS, 0).await;
    is_of_now("collect stopped on the day", true).await;
    let again = "UPDATE job SET state = 'running', ended = NULL";
    db.postgres().batch_execute(again).await.unwrap();
    is_of_now("an import stopped after it", false).await;

    let none = "DELETE FROM batch";
    db.postgres().batch_execute(none).await.unwrap();
    is_of_now("no writer has said anything", false).await;
}

mod problem {
    use std::time::Duration;

    use super::{A1, ALL, Budget, bodies, budget, database, direct, filter, query, rebuild};

    /// 2026-11-01 00:00:00 UTC, the start of the month of most events.
    const MONTH: u64 = super::NOV;

    // Property (`problem::fits_passes`): the `since` of `fits` makes the same count pass, for a count with a `since` and
    // for one with none, on a record whose events are mostly of its last month; the count is then exact. `fits` is null
    // for a count that no window makes fit, as all its events are of one second, and for one whose time ended. Source of
    // truth: docs/spec/api.md#errors, and a direct query over `events`.
    #[tokio::test]
    async fn fits_passes() {
        let db = database().await;
        // three years with 3,000 events, a month with 60,000, and 40,000 of another kind in the last second
        let end = MONTH + 60_000 * 40;
        for (salt, n, kind, at) in [
            ("a", 3_000, "1", "1698796800 + number * 31000".to_owned()),
            ("b", 60_000, "1", format!("{MONTH} + number * 40")),
            ("c", 40_000, "7", end.to_string()),
        ] {
            bodies(&db, salt, n, [kind, "SHA256('a')", &at, "[]"]).await;
        }
        rebuild(&db, &ALL).await;
        let q = query(&db).await;
        let small = budget(20_000);
        let refused = async |json: &str, budget: Budget| {
            let problem = q
                .count(&filter(json), None, budget)
                .await
                .unwrap_err()
                .problem();
            assert_eq!(problem.kind, "/docs/problems#query-too-broad", "{json}");
            problem.fits.unwrap()
        };
        for since in [None, Some(MONTH - 86_400)] {
            let of = |since: Option<u64>| match since {
                Some(since) => format!(r#"{{"kinds": [1], "until": {end}, "since": {since}}}"#),
                None => format!(r#"{{"kinds": [1], "until": {end}}}"#),
            };
            let fits = refused(&of(since), small).await.unwrap();
            assert!(fits.estimate && fits.since > since.unwrap_or(0), "{fits:?}");
            let counted = q.count(&filter(&of(Some(fits.since))), None, small).await;
            let above = direct(&db, &format!("kind = 1 AND created_at >= {}", fits.since)).await;
            assert!(!above.is_empty(), "{fits:?}");
            let above = u64::try_from(above.len()).unwrap();
            assert_eq!(counted.unwrap().count, Some(above), "{fits:?}");
        }

        let of_a_second = format!(r#"{{"kinds": [7], "until": {end}}}"#);
        assert_eq!(refused(&of_a_second, small).await, None);
        let no_time = Budget {
            max_time: Duration::ZERO,
            ..budget(1_000_000)
        };
        assert_eq!(refused(r#"{"kinds": [1]}"#, no_time).await, None);
    }

    // Property (`problem::fits_holds_an_event`): on a record that ended years ago the `since` of `fits` is before its last
    // event, on each path of a count: of the years after it a table that no month cuts still has a granule, so they fit too.
    // `fits` is null for a filter that no event has, whose tables have rows. Source of truth: docs/spec/api.md#errors, and a
    // direct query over `events`.
    #[tokio::test]
    async fn fits_holds_an_event() {
        let db = database().await;
        // 60,000 events of March to December 2020 with a tag, and as many of another author with another tag
        let of_a = format!("unhex('{A1}')");
        for (author, tag) in [(of_a.as_str(), "x"), ("SHA256('b')", "y")] {
            let tags = format!("[['t', '{tag}']]");
            let at = "1583020800 + number * 400";
            bodies(&db, tag, 60_000, ["1", author, at, &tags]).await;
        }
        rebuild(&db, &ALL).await;
        let q = query(&db).await;
        let small = budget(20_000);
        let refused = async |json: &str| {
            let problem = q
                .count(&filter(json), None, small)
                .await
                .unwrap_err()
                .problem();
            assert_eq!(problem.kind, "/docs/problems#query-too-broad", "{json}");
            problem.fits.unwrap()
        };
        let by_a = format!("pubkey = {of_a}");
        for (fields, cond) in [
            (r#""kinds": [1]"#.to_owned(), "kind = 1"),
            (format!(r#""authors": ["{A1}"]"#), &by_a),
            (r##""#t": ["x"]"##.to_owned(), &by_a),
        ] {
            let since = refused(&format!("{{{fields}}}")).await.unwrap().since;
            let scan = direct(&db, &format!("{cond} AND created_at >= {since}")).await;
            assert!(!scan.is_empty(), "{fields} {since}");
            let f = filter(&format!(r#"{{{fields}, "since": {since}}}"#));
            let counted = q.count(&f, None, small).await.unwrap().count;
            assert_eq!(
                counted,
                Some(u64::try_from(scan.len()).unwrap()),
                "{fields}"
            );
        }
        let none = format!(r##"{{"authors": ["{A1}"], "#t": ["y"]}}"##);
        assert_eq!(refused(&none).await, None);
    }
}

/// `of` without its instant.
fn timeless(of: Option<CountCoverage>) -> Option<CountCoverage> {
    of.map(|c| CountCoverage { as_of_ms: 0, ..c })
}

/// A history session of the relay `relay`, whose number it has, that asked November and wrote it up to `to`.
async fn session(db: &TempDb, relay: u32, to: u64, found: u64, status: &str) {
    let (until, started) = (NOV + 30 * DAY - 1, NOV + 40 * DAY);
    run(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, status) VALUES \
             ({relay}, {relay}, 'anon', 'req', '{{\"since\":{NOV},\"until\":{until},\"skipped\":[[20000,29999]]}}', {NOV}, \
              {to}, {started}, {}, {found}, '{status}')",
            started + 10
        ),
    )
    .await;
}

// Property: how complete a number is costs no more in a record with a long past: neither the checks nor the sessions are
// read, and of the windows that the sessions covered only those of the days that the statistics have not closed; and a
// relay that collect tried without a session is among the read ones from its last try on. Source of truth: the rows
// written here, 259,200 checks of the census in the month and 300,000 sessions of the ten months before it, each over a
// budget of 50,000.
#[tokio::test]
async fn how_complete_reads_no_past() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let checks = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status)";
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)"
            .to_owned(),
        format!(
            "{checks} SELECT if(number % 2 = 0, 'open', 'read'), number % 9000, number % 9000, {NOV} + number * 10, 1, 1, 1, \
             'ok' FROM numbers(400000)"
        ),
        format!(
            "{checks} VALUES ('open', 2, 2, {}, 0, 1, 128, 'fail'), ('open', 3, 3, {}, 0, 1, 128, 'fail')",
            NOV + DAY,
            NOV + 20 * DAY
        ),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT 1000 + number, 5 + number % 1500, 'anon', 'req', '{{}}', 0, 1, {past} + number * 86, \
                    {past} + number * 86 + 5, 'ok' FROM numbers(300000)",
            past = NOV - 300 * DAY
        ),
        // each of those relays goes on
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT 400000 + number, 5 + number, 'anon', 'req', '{{}}', 0, 1, {late}, {late} + 5, 'ok' FROM numbers(1500)",
            late = NOV + 2 * DAY
        ),
    ] {
        run(&db, &sql).await;
    }
    session(&db, 4, NOV + 25 * DAY, 9, "ok").await;
    // the engine leaves out a part that has no row that is asked for, and a merged one has both
    merge(&db, &["checks", "sessions"]).await;
    done(
        &db,
        "coverage_span",
        u16::try_from(NOV / DAY).unwrap(),
        "ok",
    )
    .await;
    for q in [query(&db).await, anonymous(&db).await] {
        for (since, read, whole) in [
            (NOV, 1503, 1),
            (NOV + 10 * DAY, 2, 1),
            (NOV + 21 * DAY, 1, 1),
            (NOV + 31 * DAY, 1, 0),
        ] {
            let until = NOV + 25 * DAY - 1;
            let f = filter(&format!(
                r#"{{"kinds": [1], "since": {since}, "until": {}}}"#,
                until.max(since + DAY)
            ));
            let doc = q.count(&f, None, budget(50_000)).await.unwrap();
            let found = doc.coverage.map(|c| (c.relays_collected, c.relays_covered));
            assert_eq!(found, Some((read, whole)), "{since}: {:?}", doc.missing);
        }
    }
}

// Property: with no closed day, as after a restore of a long record until its statistics are there again, how complete a
// number is comes to the caller in a few rows for each relay, not in one for each day of its past; and it says the same as
// with few sessions. Source of truth: the rows written here, three relays with a window for each of 100,000 past
// sessions, and `result_rows` of ClickHouse's own `system.query_log`.
#[tokio::test]
async fn a_long_past_with_no_closed_day() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let past = NOV - 1000 * DAY;
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)"
            .to_owned(),
        "TRUNCATE TABLE derived_state".to_owned(),
        "TRUNCATE TABLE coverage_span".to_owned(),
        "TRUNCATE TABLE relay_span".to_owned(),
        // each session covers 860 s, with a second in common with the one before it
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, status) \
             SELECT 1000 + number, 1 + number % 3, 'anon', 'req', '{{}}', {past} + intDiv(number, 3) * 859, \
                    {past} + intDiv(number, 3) * 859 + 860, {past} + number * 280, {past} + number * 280 + 5, 1, 'ok' \
             FROM numbers(300000)"
        ),
        // one of the first relay that covered nothing, found an event and did not ask for kind 1: it takes nothing away
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, status) \
             VALUES (900000, 1, 'anon', 'req', '{{\"skipped\":[[1,1]]}}', {past} + 5, {past} + 5, {past}, {past} + 5, 1, 'ok')"
        ),
    ] {
        run(&db, &sql).await;
    }
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    for q in [&q, &visitor] {
        // all of the past, and a day that no session covered
        for (since, until, whole) in [(past, past + 990 * DAY, 3), (NOV - DAY, NOV - 1, 0)] {
            let f = filter(&format!(
                r#"{{"kinds": [1], "since": {since}, "until": {until}}}"#
            ));
            let doc = q.count(&f, None, ANSWER).await.unwrap();
            let found = doc.coverage.map(|c| (c.relays_collected, c.relays_covered));
            let read = if since == past { 3 } else { 0 };
            assert_eq!(found, Some((read, whole)), "{since}: {:?}", doc.missing);
        }
    }
    let given: Vec<u64> = db
        .query_log(
            "SELECT result_rows FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND query_kind = 'Select' AND query LIKE '%FROM session_span%' AND query NOT LIKE '%query_log%'",
            4,
        )
        .await;
    assert_eq!(given.len(), 4, "{given:?}");
    assert!(given.iter().all(|rows| *rows <= 9), "{given:?}");
}

// Property: a count says for its own time how many relays were read and how many gave all of it: a relay that gave the
// half of the month, and one whose session is still open, are among the read ones and gave none; so says the line to cite
// it with. It is so before the first closed day of the statistics and after it, when the closed spans say it; a relay
// whose oldest event is younger than the month could not hold any of it. History asks for nothing before its first day,
// so a count of that time has a word in place of 0 relays, and one of a longer time names the part that is asked. A
// filter of ids asks for no time. A coverage over the budget is left out and the number stays. Source of truth: the
// sessions and the spans written here, by hand; docs/spec/statistics.md#coverage. A visitor learns the same of a kind that
// he gets; a number over every kind names in its line those that it leaves out, and of a private message alone he gets a
// word and nothing beside it.
#[tokio::test]
async fn says_how_complete() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    bodies(&db, "b", 2, ["4", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let (first, end) = (NOV - 10 * DAY, NOV + 30 * DAY);
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{{\"default\":\"full\"}}', {first})"
        ),
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test'), \
         (3, 'wss://r3.example.com', 'clearnet', 3, now64(3), 'test')"
            .to_owned(),
    ] {
        run(&db, &sql).await;
    }
    session(&db, 1, end, 3, "ok").await;
    session(&db, 2, NOV + 15 * DAY, 1, "refused_age").await;
    session(&db, 3, end, 0, "open").await;
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    let month = format!(r#"{{"kinds": [1], "since": {NOV}, "until": {}}}"#, end - 1);
    let shown = async |json: &str, by| visitor.count(&filter(json), by, ANSWER).await.unwrap();
    let of = async |json: &str, by| {
        let f = filter(json);
        let doc = q.count(&f, by, ANSWER).await.unwrap();
        // the two reads side by side say what they say in turn
        let (number, beside) = q.count_parts(&f, by, ANSWER);
        let parts = async { tokio::join!(number, in_a_slot(beside)) };
        let beside = q.counted(ANSWER, parts).await.unwrap();
        let said = |doc: &CountDoc| {
            let mut doc = doc.clone();
            doc.cost = Cost::default();
            doc.coverage = timeless(doc.coverage);
            doc
        };
        assert_eq!(said(&beside), said(&doc));
        let (doc, shown) = (said(&doc), shown(json, by).await);
        let shown = CountDoc {
            coverage: timeless(shown.coverage),
            ..shown
        };
        assert_eq!(
            (shown.coverage, &shown.missing),
            (doc.coverage, &doc.missing)
        );
        assert!(beside.cost.rows.is_some() && shown.cost.rows.is_none());
        if !f.kinds.is_empty() {
            assert_eq!((shown.count, &shown.cite), (doc.count, &doc.cite));
        }
        doc
    };
    let coverage = |since, (relays_covered, relays_collected), low_coverage| CountCoverage {
        as_of_ms: 0,
        since,
        until: Some(end - 1),
        relays_covered,
        relays_collected,
        low_coverage,
    };

    let doc = of(&month, None).await;
    assert_eq!(doc.coverage, Some(coverage(NOV, (1, 3), true)));
    let said = "stored here so far; 1 of 3 relays read for this month (low coverage)";
    assert_eq!((doc.count, &*doc.said()), (Some(3), said));
    let cite = doc.cite.unwrap();
    let command = format!(
        "bigbrotr query '{{\"kinds\":[1],\"since\":{NOV},\"sort\":\"created_at\",\"until\":{}}}' --count",
        end - 1
    );
    assert!(
        cite.contains(" · count 2026-11, kinds 1 · as of the start of this record · "),
        "{cite}"
    );
    assert!(
        cite.ends_with(&format!(" · relays covered 1 of 3 · {command}")),
        "{cite}"
    );
    let by_day = of(&month, Some(GroupBy::Day)).await;
    assert_eq!(by_day.coverage, Some(coverage(NOV, (1, 3), true)));
    assert!(
        by_day
            .cite
            .unwrap()
            .ends_with(&format!("{command} --by day"))
    );

    let of_relay = |n: u8| month.replace('{', &format!(r#"{{"relay": "wss://r{n}.example.com", "#));
    let (whole, none) = (of(&of_relay(1), None).await, of(&of_relay(3), None).await);
    assert_eq!(whole.coverage, Some(coverage(NOV, (1, 1), false)));
    assert_eq!(none.coverage, Some(coverage(NOV, (0, 1), true)));
    // a kind that is not collected asks nothing of a relay
    let doc = of(&month.replace("[1]", "[1, 20001]"), None).await;
    assert_eq!(doc.coverage, Some(coverage(NOV, (1, 3), true)));

    // no relay gives everybody the events of a restricted kind
    let secret = filter(&month.replace("[1]", "[1, 4]"));
    let doc = q.count(&secret, None, ANSWER).await.unwrap();
    assert_eq!(timeless(doc.coverage), Some(coverage(NOV, (0, 3), true)));

    let longer = of(&format!(r#"{{"until": {}}}"#, end - 1), None).await;
    assert_eq!(longer.coverage, Some(coverage(first, (0, 3), true)));
    assert!(
        longer
            .said()
            .ends_with("0 of 3 relays read for this time (low coverage)")
    );
    // of the restricted kinds: 2 events of this record, which the number of a visitor does not have
    let all = format!(r#"{{"until": {}}}"#, end - 1);
    let less = shown(&all, None).await;
    assert_eq!((longer.count, less.count), (Some(5), Some(3)));
    let words = " · count ..2026-11-30, kinds all but 4, 78, 1059, 30078 · ";
    let (said, whole) = (less.cite.unwrap(), longer.cite.unwrap());
    assert!(said.contains(words) && !whole.contains("all but"), "{said}");
    let both = shown(&month.replace("[1]", "[1, 4]"), None).await;
    assert_eq!(
        (both.count, &both.restricted_kinds[..]),
        (Some(3), &[4][..])
    );
    assert_eq!(both.cite, of(&month, None).await.cite);
    let hidden = shown(&month.replace("[1]", "[4]"), None).await;
    let word = vec![("count".to_owned(), MissingWord::RestrictedKind)];
    assert_eq!((hidden.count, hidden.coverage), (None, None));
    assert_eq!((hidden.cite, hidden.missing.0), (None, word));
    // up to the request: no second of a clock
    let open = of(&month.replace(&(end - 1).to_string(), "4000000000"), None).await;
    assert_eq!(open.coverage.unwrap().until, None);
    let before = of(&format!(r#"{{"until": {}}}"#, first - 1), None).await;
    let word = |word| vec![("coverage".to_owned(), word)];
    assert_eq!(
        (before.count, before.coverage, before.missing.0),
        (Some(0), None, word(MissingWord::NotCollected))
    );
    let id = direct(&db, "1").await.remove(0);
    let of_id = of(&format!(r#"{{"ids": ["{id}"]}}"#), None).await;
    assert_eq!((of_id.coverage, of_id.missing.0.len()), (None, 0));
    assert_eq!(of_id.said(), "stored here so far");

    // the night closes the day of the sessions: its spans are read, and not the sessions again
    let day = NOV / DAY + 40;
    let span = |relay: u32| {
        format!("({relay}, 'anon', 'req', [({NOV}, {end}, [(20000, 29999)])], [], [], {day})")
    };
    run(
        &db,
        &format!("INSERT INTO coverage_span VALUES {}, {}", span(1), span(2)),
    )
    .await;
    let relay_spans = format!(
        "INSERT INTO relay_span (relay, first_ca, last_ca) VALUES (1, {NOV}, {end}), (2, {NOV}, {end})"
    );
    run(&db, &relay_spans).await;
    done(&db, "coverage_span", u16::try_from(day).unwrap(), "ok").await;
    let doc = of(&month, None).await;
    assert_eq!(doc.coverage, Some(coverage(NOV, (2, 3), true)));
    // the day of a removal of months writes each row again; one that it left out still has them, and says nothing
    let removal = format!(
        "INSERT INTO prune_log (id, at, what, arg, state, updated) VALUES (1, {}, 'keep', '[202511]', 'done', now64(3))",
        day * DAY + 60
    );
    run(&db, &removal).await;
    let left_out = span(2).replace(&format!("{day})"), &format!("{})", day - 1));
    for (second, covered) in [(span(2), 2), (left_out, 1), (span(2), 2)] {
        run(&db, "TRUNCATE TABLE coverage_span").await;
        run(
            &db,
            &format!("INSERT INTO coverage_span VALUES {}, {second}", span(1)),
        )
        .await;
        let doc = of(&month, None).await;
        assert_eq!(doc.coverage, Some(coverage(NOV, (covered, 3), true)));
    }
    run(&db, "TRUNCATE TABLE prune_log").await;
    run(&db, "TRUNCATE TABLE relay_span").await;
    run(
        &db,
        &relay_spans.replace(&format!("(2, {NOV}"), &format!("(2, {end}")),
    )
    .await;
    let doc = of(&month, None).await;
    assert_eq!(doc.coverage, Some(coverage(NOV, (1, 3), true)));

    run(
        &db,
        "INSERT INTO collect_span (relay, first_at, last_at) SELECT 100 + number, now64(3), now64(3) FROM numbers(100000)",
    )
    .await;
    let doc = q
        .count(&filter(&month), None, budget(50_000))
        .await
        .unwrap();
    assert_eq!(
        (doc.count, doc.coverage, doc.missing.0),
        (Some(3), None, word(MissingWord::OverBudget))
    );
}

// Property: a second that a session could not read whole is not among those that its relay gave, although it is inside a span:
// it takes the relay out of a count of this second alone and of one of 9 seconds, and not of one of 10, of which 9 are
// 90%. It counts where the sessions of another access, or of a day after the closed ones, covered it. The first and the
// last second of a span are such seconds too, and the span beside it keeps its own kinds. The same for a visitor. Source of
// truth: docs/spec/statistics.md#coverage, and the spans written here, by hand.
#[tokio::test]
async fn a_saturated_second_is_not_covered() {
    let db = database().await;
    let (end, day, hole) = (NOV + 30 * DAY, NOV / DAY + 40, NOV + 15 * DAY);
    let level = r#"{"default":"full"}"#;
    let whole = format!("[({NOV}, {end}, [])], [], [], {day}");
    let holed = format!("[({NOV}, {end}, [])], [{hole}], [], {day}");
    // two spans that meet behind the hole; the first second of the later one is a hole too, and it skips another kind
    let next = hole + 1;
    let meet = format!(
        "[({NOV}, {next}, [(8, 8)]), ({next}, {end}, [(9, 9)])], [{hole}, {next}], [], {day}"
    );
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        format!("INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{level}', {NOV})"),
        "INSERT INTO collect_span (relay, first_at, last_at) SELECT number + 1, now64(3), now64(3) FROM numbers(5)"
            .to_owned(),
        format!("INSERT INTO relay_span (relay, first_ca, last_ca) SELECT number + 1, {NOV}, {end} FROM numbers(5)"),
        format!(
            "INSERT INTO coverage_span VALUES (1, 'anon', 'req', {whole}), (2, 'anon', 'req', {holed}), \
             (3, 'anon', 'req', {holed}), (3, 'auth', 'req', {whole}), (4, 'anon', 'req', {holed}), (5, 'anon', 'req', {meet})"
        ),
        format!("INSERT INTO session_span VALUES ({}, 4, 'anon', 'req', [({hole}, {next}, [], 1)])", day + 1),
    ] {
        run(&db, &sql).await;
    }
    done(&db, "coverage_span", u16::try_from(day).unwrap(), "ok").await;
    for (since, until, kind, covered) in [
        (hole, hole, 1, 3),
        (next, next, 1, 4),
        (next + 1, next + 1, 1, 5),
        (hole - 1, hole - 1, 1, 5),
        (hole - 8, hole, 1, 3),
        (hole - 9, hole, 1, 5),
        (NOV, end - 1, 1, 5),
        // of the relay 5 the kind of the first span alone, and of the second one alone
        (hole - 1, hole - 1, 8, 4),
        (hole - 1, hole - 1, 9, 5),
        (next + 1, next + 1, 9, 4),
    ] {
        let json = format!(r#"{{"kinds": [{kind}], "since": {since}, "until": {until}}}"#);
        for q in [query(&db).await, anonymous(&db).await] {
            let doc = q.count(&filter(&json), None, ANSWER).await.unwrap();
            let said = doc.coverage.map(|c| (c.relays_covered, c.relays_collected));
            assert_eq!(said, Some((covered, 5)), "{json}");
        }
    }
}

/// The answers of `q` and of a core that keeps nothing for one count, without their instants, and that of `q`.
async fn beside_a_read(
    q: &Query,
    fresh: &Query,
    json: &str,
) -> ([Option<CountCoverage>; 2], Option<i64>) {
    let of = async |q: &Query| q.count(&filter(json), None, ANSWER).await.unwrap().coverage;
    let (kept, read) = (of(q).await, of(fresh).await);
    ([timeless(kept), timeless(read)], kept.map(|c| c.as_of_ms))
}

// Property: a core that keeps the windows of the history says what a read of this second says at once after each change
// that takes something from them: another name of a relay, a horizon that an audit found, a day that closed, a month that a
// prune took, statistics that start anew as after a restore, another level. What only adds to them is not in them, neither
// what a relay gave nor a new relay: until they are read again they are those of the instant that they name. It is so for
// the operator and for a visitor, whose core has windows of its own. Source of truth: a core that keeps nothing beside each answer
// (`says_how_complete` has it by hand), and docs/spec/api.md#count-windows.
#[tokio::test]
async fn kept_windows_never_say_more() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let end = NOV + 30 * DAY;
    let config = |at: u8, level: &str| {
        format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels, since) \
             VALUES ({at}, unhex(repeat('0{at}', 32)), 'all', '{level}', {NOV})"
        )
    };
    run(&db, "TRUNCATE TABLE config_log").await;
    run(&db, &config(1, r#"{"default":"full"}"#)).await;
    for relay in 1..=4 {
        session(&db, relay, end, 1, "ok").await;
    }
    let cores = [
        (query(&db).await.keeping(LOOK), query(&db).await),
        (anonymous(&db).await.keeping(LOOK), anonymous(&db).await),
    ];
    let month = format!(r#"{{"kinds": [1], "since": {NOV}, "until": {}}}"#, end - 1);
    let both = |c: [Option<CountCoverage>; 2]| {
        c.map(|c| c.map(|c| (c.relays_covered, c.relays_collected)))
    };
    let mut before = Vec::new();
    for (q, fresh) in &cores {
        let (said, at) = beside_a_read(q, fresh, &month).await;
        assert_eq!(both(said), [Some((4, 4)); 2]);
        before.push(at.unwrap());
    }
    // a fifth relay gives the month: the windows are those of before, and say so
    session(&db, 5, end, 1, "ok").await;
    for ((q, fresh), before) in cores.iter().zip(&before) {
        let (said, at) = beside_a_read(q, fresh, &month).await;
        assert_eq!(both(said), [Some((4, 4)), Some((5, 5))]);
        assert_eq!(at, Some(*before));
    }
    // and a sixth one is tried, which gives nothing
    let tried =
        "INSERT INTO collect_span (relay, first_at, last_at) VALUES (6, now64(3), now64(3))";
    run(&db, tried).await;
    for ((q, fresh), before) in cores.iter().zip(&before) {
        let (said, at) = beside_a_read(q, fresh, &month).await;
        assert_eq!(both(said), [Some((4, 4)), Some((5, 6))]);
        assert_eq!(at, Some(*before));
    }
    run(
        &db,
        "ALTER TABLE collect_span DELETE WHERE relay = 6 SETTINGS mutations_sync = 2",
    )
    .await;

    let day = NOV / DAY + 40;
    let closed = u16::try_from(day).unwrap();
    let spans = |relays: &[u32]| {
        let row = |relay| format!("({relay}, 'anon', 'req', [({NOV}, {end}, [])], [], [], {day})");
        let rows: Vec<String> = relays.iter().map(row).collect();
        format!("INSERT INTO coverage_span VALUES {}", rows.join(", "))
    };
    let canon =
        |at: &str| format!("INSERT INTO relay_canon VALUES (5, 1, {at}, now64(3), 'alias-test')");
    let horizon = |session: u32, t_min: u64, skipped: &str| {
        let at = format!("now64(3) - toIntervalMinute({session})");
        let row = format!("(4, {at}, {session}, 'anon', {NOV}, {t_min}, 1, {skipped})");
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES {row}"
        )
    };
    // the second one passes the tenth of the month, by an audit that did not ask the kind of the count, and that ended before
    // the first
    let (tenth, over) = (NOV + 3 * DAY, NOV + 3 * DAY + 1);
    let (tenth, over) = (horizon(1, tenth, "[]"), horizon(2, over, "[(1, 1)]"));
    let level = config(2, r#"{"default":"full","1":"none"}"#);
    let oldest = format!(
        "INSERT INTO relay_span (relay, first_ca, last_ca) SELECT number + 1, {NOV}, {end} FROM numbers(4)"
    );
    let all = |sql: [&str; 2]| sql.map(ToOwned::to_owned).to_vec();
    // what happens, the last day that the statistics have closed after it, where they write it, and the relays that gave
    // the month then, of those that were read
    type Step = (&'static str, Vec<String>, Option<u16>, Option<(u64, u64)>);
    let steps: [Step; 9] = [
        ("a new name that no read applies yet", vec![canon("1")], None, Some((5, 5))),
        ("and that they apply", vec!["SYSTEM RELOAD DICTIONARY canon".to_owned()], None, Some((4, 4))),
        (
            "a horizon over a tenth of the month, there twice",
            vec![
                "SYSTEM STOP MERGES retention".to_owned(),
                tenth,
                "INSERT INTO retention SELECT * FROM retention".to_owned(),
            ],
            None,
            Some((4, 4)),
        ),
        (
            "one second more, whatever its audit asked, as the two merge",
            vec![
                "SYSTEM START MERGES retention".to_owned(),
                "OPTIMIZE TABLE retention FINAL".to_owned(),
                over,
            ],
            None,
            Some((3, 4)),
        ),
        ("a day closes", vec![spans(&[1, 2, 3]), oldest], Some(closed), Some((3, 4))),
        (
            "a month goes",
            vec!["TRUNCATE TABLE coverage_span".to_owned(), spans(&[1])],
            Some(closed),
            Some((1, 4)),
        ),
        (
            "the statistics start anew",
            all(["TRUNCATE TABLE derived_state", "TRUNCATE TABLE coverage_span"]),
            None,
            Some((3, 4)),
        ),
        (
            "a restore of a time before two relays gave it",
            vec![
                "ALTER TABLE session_span DELETE WHERE relay IN (1, 2, 5) SETTINGS mutations_sync = 2"
                    .to_owned(),
            ],
            Some(1),
            Some((1, 4)),
        ),
        ("another level", vec![level], None, None),
    ];
    for (name, sql, day, expected) in steps {
        for sql in sql {
            run(&db, &sql).await;
        }
        if let Some(day) = day {
            done(&db, "coverage_span", day, "ok").await;
        }
        for (n, (q, fresh)) in cores.iter().enumerate() {
            let (said, at) = beside_a_read(q, fresh, &month).await;
            assert_eq!(both(said), [expected; 2], "{name}, core {n}");
            assert_eq!(said[0], said[1], "{name}, core {n}");
            assert!(at.is_none_or(|at| at > before[n]), "{name}, core {n}");
            // the windows of this state are given again
            let (_, again) = beside_a_read(q, fresh, &month).await;
            assert_eq!(again, at, "{name}, core {n}");
        }
    }
}

/// The statements that read the windows of the history so far, as each user sent them.
async fn window_reads(db: &TempDb, least: usize) -> Vec<String> {
    db.query_log(
        "SELECT user FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
         AND query_kind = 'Select' AND query LIKE '%FROM session_span%' AND query NOT LIKE '%query_log%'",
        least,
    )
    .await
}

// Property: counts that come together, of any filter, share one read of the windows, and later ones read none; a visitor's
// core reads its own. A read that does not fit the request leaves the number and a word, and the next count reads. A
// question that begins after the windows were read is asked anew. Windows over the bound of the memory are not kept, and
// a count reads those of its own time, with the same answer as a core that keeps nothing. Source of truth:
// docs/spec/api.md#count-windows, the rows written here, and `system.query_log`.
#[tokio::test]
async fn one_read_of_the_windows_for_all() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    run(&db, "TRUNCATE TABLE config_log").await;
    run(
        &db,
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)",
    )
    .await;
    session(&db, 1, NOV + 30 * DAY, 1, "ok").await;
    run(
        &db,
        "INSERT INTO collect_span (relay, first_at, last_at) SELECT 100 + number, now64(3), now64(3) FROM numbers(20000)",
    )
    .await;
    let q = query(&db).await.keeping(LOOK);
    let month = format!(
        r#"{{"kinds": [1], "since": {NOV}, "until": {}}}"#,
        NOV + 30 * DAY - 1
    );
    // the number fits this budget and the windows do not
    let doc = q
        .count(&filter(&month), None, budget(15_000))
        .await
        .unwrap();
    let word = vec![("coverage".to_owned(), MissingWord::OverBudget)];
    assert_eq!(
        (doc.count, doc.coverage, doc.missing.0),
        (Some(3), None, word)
    );
    assert_eq!(window_reads(&db, 1).await.len(), 1);

    let (day, all) = (
        format!(r#"{{"since": {NOV}, "until": {}}}"#, NOV + DAY),
        "{}",
    );
    let of = async |q: &Query, json: &str| {
        let doc = q.count(&filter(json), None, ANSWER).await.unwrap();
        doc.coverage.unwrap()
    };
    let (a, b, c, d) = tokio::join!(of(&q, &month), of(&q, &day), of(&q, all), of(&q, &month));
    assert_eq!((a, a.as_of_ms), (d, b.as_of_ms));
    assert_eq!(c.as_of_ms, a.as_of_ms);
    assert_eq!((a.relays_covered, a.relays_collected), (1, 20_001));
    assert_eq!(of(&q, &day).await, b);
    assert_eq!(window_reads(&db, 2).await.len(), 2);
    let visitor = anonymous(&db).await.keeping(LOOK);
    assert_eq!(
        timeless(Some(of(&visitor, &month).await)),
        timeless(Some(a))
    );
    let mut users = window_reads(&db, 3).await;
    users.sort_unstable();
    users.dedup();
    assert_eq!(users.len(), 2, "{users:?}");

    // a second that is still to come, whose own read says that history asks for nothing of it
    let late = format!(r#"{{"kinds": [1], "since": {}}}"#, common::now() + 3_600);
    let doc = q.count(&filter(&late), None, ANSWER).await.unwrap();
    assert_eq!(doc.coverage, None);

    // more relays than the memory has room for, and another state of the record
    run(
        &db,
        "INSERT INTO collect_span (relay, first_at, last_at) SELECT 100 + number, now64(3), now64(3) FROM numbers(60000)",
    )
    .await;
    done(&db, "relay_span", 0, "ok").await;
    let reads = window_reads(&db, 3).await.len();
    for more in [2, 3] {
        let (said, _) = beside_a_read(&q, &query(&db).await, &month).await;
        assert_eq!(said[0], said[1]);
        assert_eq!(said[0].unwrap().relays_collected, 60_001);
        // that of the memory once, its own, and that of the core beside it
        assert_eq!(
            window_reads(&db, reads + more).await.len(),
            reads + 1 + 2 * (more - 1)
        );
    }
}

// Property: a list of kinds that history asked many relays for is in the memory of the windows once, so they stay inside its
// bound; with a list for each relay they pass it, and each count reads for itself. Each time the relays covered a kind of
// their list, and neither a kind beside it nor every kind. Source of truth: docs/spec/api.md#count-windows, the lists
// written here, and `system.query_log`.
#[tokio::test]
async fn a_list_of_many_relays_is_kept_once() {
    let db = database().await;
    run(&db, "TRUNCATE TABLE config_log").await;
    let config = "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)";
    run(&db, config).await;
    let (until, started) = (NOV + 30 * DAY - 1, NOV + 40 * DAY);
    // the odd kinds below 2000 and `last`, as 1,001 runs of one kind
    let relays = async |first: u32, last: &str| {
        let runs = format!("arrayMap(k -> [k, k], arrayPushBack(range(1, 2000, 2), {last}))");
        run(
            &db,
            &format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, status) \
                 SELECT {first} + number, {first} + number, 'anon', 'neg', \
                        concat('{{\"since\":{NOV},\"until\":{until},\"listed\":\"l\",\"kept\":', toString({runs}), '}}'), \
                        {NOV}, {until} + 1, {started}, {started} + 10, 1, 'ok' FROM numbers(1500)"
            ),
        )
        .await;
    };
    let q = query(&db).await.keeping(LOOK);
    let of = async |kinds: &str| {
        let json = format!(r#"{{{kinds}"since": {NOV}, "until": {until}}}"#);
        let doc = q.count(&filter(&json), None, ANSWER).await.unwrap();
        let of = doc.coverage.unwrap();
        (of.relays_covered, of.relays_collected)
    };
    let counts = async || {
        [
            of(r#""kinds": [1], "#).await,
            of(r#""kinds": [2], "#).await,
            of("").await,
        ]
    };
    relays(1_000, "3000").await;
    assert_eq!(counts().await, [(1_500, 1_500), (0, 1_500), (0, 1_500)]);
    assert_eq!(window_reads(&db, 1).await.len(), 1);

    relays(10_000, "3001 + number").await;
    done(&db, "relay_span", 0, "ok").await;
    assert_eq!(counts().await, [(3_000, 3_000), (0, 3_000), (0, 3_000)]);
    // the one for the memory, which passes the bound, and that of each count
    assert_eq!(window_reads(&db, 5).await.len(), 5);
}

// Property: a count from the kept windows says to each class of callers, word for word, what a read of the same class says:
// of a relay with a secret path nothing by its URL to those who may not see it, of a restricted kind no number and no
// coverage to a visitor, of the other kinds the same coverage; and each class has read its own windows, so none learns
// from another one. Source of truth: a core that keeps nothing, for each class; docs/spec/security.md#public-mode.
#[tokio::test]
async fn kept_windows_tell_no_class_more() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{NOV} + number");
    bodies(&db, "a", 3, ["1", &author, &at, "[]"]).await;
    bodies(&db, "b", 2, ["4", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let secret = format!("wss://r1.example.com/{}", "f1e2d3c4b5a6f7e8".repeat(4));
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)"
            .to_owned(),
        format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
             (1, '{secret}', 'clearnet', 1, now64(3), 'test'), \
             (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')"
        ),
    ] {
        run(&db, &sql).await;
    }
    session(&db, 1, NOV + 30 * DAY, 3, "ok").await;
    session(&db, 2, NOV + 15 * DAY, 1, "ok").await;
    let time = format!(r#""since": {NOV}, "until": {}"#, NOV + 30 * DAY - 1);
    let filters = [
        format!(r#"{{"kinds": [1], {time}}}"#),
        format!(r#"{{"kinds": [4], {time}}}"#),
        format!(r#"{{"kinds": [1, 4], {time}}}"#),
        format!(r#"{{{time}}}"#),
        format!(r#"{{"relay": "{secret}", {time}}}"#),
        format!(r#"{{"relay": "wss://r2.example.com", {time}}}"#),
    ];
    let said = async |q: &Query, json: &str| {
        let doc = q.count(&filter(json), None, ANSWER).await;
        let doc = doc.map(|doc| CountDoc {
            coverage: timeless(doc.coverage),
            cost: Cost::default(),
            ..doc
        });
        format!("{:?}", doc.map_err(|e| e.problem()))
    };
    let (kept, fresh) = (query(&db).await.keeping(LOOK), query(&db).await);
    let classes = [
        (kept.hiding_paths(), fresh.hiding_paths()),
        (anonymous(&db).await.keeping(LOOK), anonymous(&db).await),
        (kept, fresh),
    ];
    let mut of_secret = Vec::new();
    for (n, (kept, fresh)) in classes.iter().enumerate() {
        for json in &filters {
            let want = said(fresh, json).await;
            for _ in 0..2 {
                assert_eq!(said(kept, json).await, want, "class {n}: {json}");
            }
            if json.contains(&secret) {
                of_secret.push(want.contains("relays_covered: 1"));
            }
        }
    }
    assert_eq!(of_secret, [false, false, true]);
    // each class once for its memory, and the core beside it for each count that has a coverage
    let own = |json: &&String| !json.contains(&secret);
    let seen = filters.iter().filter(own).count();
    let of_fresh = seen + (seen - 1) + filters.len();
    let reads = window_reads(&db, 3 + of_fresh).await;
    assert_eq!(reads.len(), 3 + of_fresh, "{reads:?}");
}

// Property: nobody waits for how complete a number is that is not given: one that is refused, one of a kind that the
// caller does not get. In one slot the second read then does not start, with a budget that would leave its own word.
// Source of truth: docs/spec/api.md#counts.
#[tokio::test]
async fn no_number_no_coverage() {
    let db = fixture().await;
    let kinds = |kinds: &str| filter(&format!(r#"{{"kinds": {kinds}, "since": 1}}"#));
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    let few = kinds("[1]");
    let (number, beside) = q.count_parts(&few, None, budget(1));
    assert!(number.await.is_err());
    assert_eq!(beside.await.unwrap().behind, Behind(Err(None)));
    let hidden = kinds("[4]");
    let (number, beside) = visitor.count_parts(&hidden, None, ANSWER);
    assert!(number.await.is_ok());
    assert_eq!(beside.await.unwrap().behind, Behind(Err(None)));
    // of a number that is there
    let (number, beside) = q.count_parts(&hidden, None, ANSWER);
    assert!(number.await.is_ok());
    assert_ne!(beside.await.unwrap().behind, Behind(Err(None)));
}

// Property: a number whose budget leaves no room for what its line rests on is given alone: no coverage and no line, each
// with its word. Source of truth: docs/spec/api.md#counts, and a relay map of 20,000 rows over a budget of 15,000.
#[tokio::test]
async fn a_number_alone() {
    let db = fixture().await;
    let map = "INSERT INTO relay_canon SELECT number, number, 1, now64(3), 'alias-test' FROM numbers(20000)";
    run(&db, map).await;
    let f = filter(r#"{"kinds": [1], "since": 1}"#);
    let q = query(&db).await;
    let whole = q.count(&f, None, ANSWER).await.unwrap();
    assert!(whole.count.is_some() && whole.cite.is_some());
    let alone = q.count(&f, None, budget(15_000)).await.unwrap();
    let words = ["coverage", "cite"].map(|part| (part.to_owned(), MissingWord::OverBudget));
    assert_eq!((alone.coverage, alone.cite), (None, None));
    assert_eq!(
        (alone.count, alone.missing.0),
        (whole.count, words.to_vec())
    );
}

// Property: a relay whose session began before the time of a count and went on into it was read in that time, also
// while the session is open, whose row has no end yet; one whose session ended before that time was not. So a count of
// the last hour does not say that no relay was read while collect reads. Source of truth: the sessions written here as
// collect writes them (docs/spec/data.md#sessions), and docs/spec/api.md#counts ("at any time since `since`").
#[tokio::test]
async fn a_session_that_goes_on_was_read() {
    let db = database().await;
    let config = "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)";
    for sql in [
        "TRUNCATE TABLE config_log",
        config,
        "SYSTEM STOP MERGES sessions",
    ] {
        run(&db, sql).await;
    }
    let now = common::now();
    let hour = 3_600;
    let session = async |id: u32, relay: u32, method: &str, started: u64, ended: Option<u64>| {
        let (ended, status) = ended.map_or((0, "open"), |ended| (ended, "ok"));
        let sql = format!(
            "INSERT INTO sessions (id, relay, access, method, started, ended, status) \
             VALUES ({id}, {relay}, 'anon', '{method}', {started}, {ended}, '{status}')"
        );
        run(&db, &sql).await;
    };
    // still open; ended in the hour; ended before it, with the row of its start beside the last one; begun in it
    session(1, 1, "live", now - 20 * hour, None).await;
    session(2, 2, "live", now - 20 * hour, Some(now - 600)).await;
    session(3, 3, "live", now - 20 * hour, None).await;
    session(3, 3, "live", now - 20 * hour, Some(now - 2 * hour)).await;
    session(4, 4, "live", now - 600, None).await;
    // history goes on beside a live session that ended
    session(5, 5, "neg", now - 20 * hour, None).await;
    session(6, 5, "live", now - 19 * hour, Some(now - 2 * hour)).await;
    let since = |back: u64| filter(&format!(r#"{{"kinds": [1], "since": {}}}"#, now - back));
    for q in [query(&db).await, anonymous(&db).await] {
        for (back, collected) in [(hour, 4), (3 * hour, 5), (21 * hour, 5)] {
            let doc = q.count(&since(back), None, ANSWER).await.unwrap();
            let read = doc.coverage.map(|c| c.relays_collected);
            assert_eq!(read, Some(collected), "{back}: {}", doc.said());
        }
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
