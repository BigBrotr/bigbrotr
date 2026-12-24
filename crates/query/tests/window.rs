//! The window (docs/spec/api.md#read-paths, the row "only `since` / `until`, or no field") on the engines of
//! compose.yaml: the events of every kind through `by_time`, newest first, an hour at a time. Every expected answer is
//! a direct query over `events`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_query::Newest;
use bigbrotr_store::testkit::TempDb;
use common::{
    A1, ALL, ANSWER, Reads, T0, bodies, budget, database, direct, filter, ids_of, merge, now,
    query, rebuild, rows, too_broad,
};

/// 20,000 events of each of 3 kinds, of one author, over the 10 h before now; one part a table.
async fn fixture() -> TempDb {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{} - intDiv(number * 36000, 60000)", now());
    bodies(
        &db,
        "w",
        60_000,
        ["[1, 7, 1111][number % 3 + 1]", &author, &at, "[]"],
    )
    .await;
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_time"]).await;
    db
}

// Property: a window reads `by_time` with no condition on the kind, so the first page holds an event of a kind that no
// other row has, with no job of the day run, and 300 kinds of one event each come on one page. Source of truth:
// `system.query_log`, as admin, and a direct query over `events`.
#[tokio::test]
async fn no_kind_condition() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    bodies(&db, "kinds", 300, ["1000 + number", &author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let last = (T0 + 1_000).to_string();
    bodies(&db, "last", 1, ["54321", &author, &last, "[]"]).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let expected = direct(&db, "1").await;
    let reads = Reads::from_now(&db).await;
    for json in [
        format!(
            r#"{{"since": {T0}, "until": {}, "limit": 500}}"#,
            T0 + 1_000
        ),
        r#"{"limit": 500}"#.to_owned(),
    ] {
        let page = q
            .events(&filter(&json), Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap();
        assert_eq!(page.page.plan, "by_time");
        assert_eq!(page.items.as_ref().unwrap()[0].event.kind, 54_321);
        assert_eq!(ids_of(&page), expected, "{json}");
    }
    let reads = reads.of(&db, "by_time").await;
    assert!(reads.len() >= 2, "{reads:?}");
    for read in &reads {
        let conditions = read.sql.split_once(" WHERE ").unwrap().1;
        assert!(!conditions.contains("kind"), "{}", read.sql);
    }
}

// Property: a window starts with its newest hour also when the whole table fits the budget, for the engine reads and
// sorts every row of what it is asked. Source of truth: `system.query_log`, as admin: the hour of 6,000 rows is up to
// one granule more for each kind, the table 60,000.
#[tokio::test]
async fn never_the_whole_table() {
    let db = fixture().await;
    let q = query(&db).await;
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(&filter("{}"), Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(page.page.plan, "by_time");
    assert_eq!(ids_of(&page), direct(&db, "1").await[..100]);
    let reads = reads.of(&db, "by_time").await;
    assert!(rows(&reads) <= 12_000, "{reads:?}");
}

// Property: the newest page of a window comes inside a budget that the table does not fit, and a second with more rows
// than the budget is refused with "add kinds". Source of truth: a direct query over `events`, `system.query_log`, as
// admin, and docs/spec/api.md#read-paths.
#[tokio::test]
async fn sliced_inside_budget() {
    let db = fixture().await;
    let q = query(&db).await;
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(&filter("{}"), Newest::OfAnyDate, None, budget(20_000))
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "1").await[..100]);
    let reads = reads.so_far(&db).await;
    assert!(rows(&reads) <= 20_000, "{reads:?}");

    let author = format!("unhex('{A1}')");
    let kind = "if(number % 2 = 0, 1, 7)";
    bodies(&db, "crowd", 5_000, [kind, &author, &T0.to_string(), "[]"]).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["by_time"]).await;
    let f = filter(&format!(r#"{{"since": {}, "until": {T0}}}"#, T0 - 3_600));
    let (estimate, fix) = too_broad(
        &q.events(&f, Newest::OfAnyDate, None, budget(1_000))
            .await
            .unwrap_err(),
    );
    assert!(estimate.unwrap() >= 5_000, "{estimate:?}");
    assert!(fix.iter().any(|f| f == "add kinds"), "{fix:?}");
}
