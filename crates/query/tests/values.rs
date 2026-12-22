//! The sorted reads of several key values (docs/spec/api.md#read-paths, "The rest of the range of a sorted read" to
//! "The refusal") on the engines of compose.yaml: quiet values get their page in a few statements, a rare match too,
//! and a refusal names fewer values. Every expected answer is a direct query over `events`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::testkit::TempDb;
use common::{
    INS, Reads, bodies, budget, database, direct, estimated, filter, ids_of, now, query, rebuild,
    rows, run, too_broad,
};

/// The quiet author `i` of 0 to 9.
fn quiet(i: usize) -> String {
    format!("{:02x}", i * 25 + 3).repeat(32)
}

fn quoted(authors: &[String]) -> String {
    let quoted: Vec<String> = authors.iter().map(|a| format!("\"{a}\"")).collect();
    quoted.join(", ")
}

/// 10 authors of 8 events each over three years among 327,600 events of others; `by_author` in 8 parts that each hold
/// all three years, as 8 insert days of history leave it, with one event of each of the authors; the other tables in one
/// part a month; the oldest of the 80 events alone has the tag `t` = `rare`. The newest events are 2 h ahead of the
/// clock, so each part has rows in the first slice however slow the host is.
async fn quiet_authors() -> TempDb {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES by_author").await;
    // each 4,096th event is of a quiet author
    let author = "if(number % 4096 = 17, unhex(repeat(lower(hex(toUInt8((intDiv(number, 4096) % 10) * 25 + 3))), 32)), \
                  SHA256(toString(number % 5000)))";
    let oldest = now() + 7_200 - 327_679 * 288;
    let at = format!("{oldest} + number * 288");
    let tags = "if(number = 17, [['t', 'rare']], [])";
    bodies(&db, "q", 327_680, ["1", author, &at, tags]).await;
    rebuild(&db, &[Locator::IdIndex, Locator::Tags, Locator::ByTime]).await;
    for part in 0..8 {
        run(
            &db,
            &format!(
                "INSERT INTO by_author (pk8, created_at, kind, id8) \
                 SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events \
                 WHERE (intDiv(created_at - {oldest}, 288) + intDiv(created_at - {oldest}, 288 * 40960)) % 8 = {part}"
            ),
        )
        .await;
    }
    db
}

// Property: ten quiet authors get all their events in at most two reads of the locator, where slices alone would cost
// a granule of each part for each author again and again, inside the budget. Source of truth: a direct query over
// `events`, `EXPLAIN ESTIMATE` and `system.query_log`, as admin.
#[tokio::test]
async fn quiet_take_the_rest() {
    let db = quiet_authors().await;
    let q = query(&db).await;
    let authors: Vec<String> = (0..10).map(quiet).collect();
    let f = filter(&format!(r#"{{"authors": [{}]}}"#, quoted(&authors)));
    let expected = direct(&db, &format!("pubkey IN ({})", unhexed(&authors))).await;
    assert_eq!(expected.len(), 80);
    let reads = Reads::from_now(&db).await;
    let page = q.events(&f, None, budget(340_000)).await.unwrap();
    assert!(page.next.is_none());
    assert_eq!(ids_of(page), expected);
    let reads = reads.so_far(&db).await;
    let locator = reads.iter().filter(|r| r.reads("by_author")).count();
    assert!(locator <= 2, "{reads:?}");
    let estimate = estimated(&db, &reads, &f).await;
    assert!(estimate <= 340_000, "{estimate}: {reads:?}");
}

fn unhexed(authors: &[String]) -> String {
    let list: Vec<String> = authors.iter().map(|a| format!("unhex('{a}')")).collect();
    list.join(", ")
}

// Property: when ten values do not fit, `fix` names fewer of them and no field to add, and each half of them passes
// under the same budget with its whole answer; so also under a budget below one granule for each value. The refusal
// says that the read is over the budget only when it is. Source of truth: a direct query over `events`, and
// docs/spec/api.md#read-paths ("The refusal") and #errors.
#[tokio::test]
async fn refusal_names_fewer() {
    let db = quiet_authors().await;
    let q = query(&db).await;
    let authors: Vec<String> = (0..10).map(quiet).collect();
    let f = filter(&format!(r#"{{"authors": [{}]}}"#, quoted(&authors)));
    for rows in [200_000, 5_000] {
        let err = q.events(&f, None, budget(rows)).await.unwrap_err();
        let (estimate, fix) = too_broad(&err);
        let estimate = estimate.unwrap();
        assert!(estimate > 10_000, "{estimate}");
        assert_eq!(fix, ["fewer authors", "use SQL for scans"]);
        // the first budget has room for one slice and not for all of them, the second for none
        let why = if estimate <= rows {
            format!("the next read of the plan by_author takes about {estimate} rows, more than")
        } else {
            format!(
                "the plan by_author would read about {estimate} rows; the budget is {rows} rows"
            )
        };
        assert_eq!(estimate <= rows, rows == 200_000, "{estimate}");
        assert!(err.to_string().starts_with(&why), "{err}");
    }
    for half in authors.chunks(5) {
        let f = filter(&format!(r#"{{"authors": [{}]}}"#, quoted(half)));
        let page = q.events(&f, None, budget(200_000)).await.unwrap();
        let expected = direct(&db, &format!("pubkey IN ({})", unhexed(half))).await;
        assert_eq!(expected.len(), 40);
        assert_eq!(ids_of(page), expected);
    }
}

/// 200,000 kind 1 events of one month, 600 of them of one author; 8 sightings an event, one of them on relay 1 for
/// each second event; 2 parts a table.
async fn relay_month() -> TempDb {
    let db = database().await;
    for table in ["events", "sightings"] {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    run(
        &db,
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')",
    )
    .await;
    for part in 0..2 {
        let row = format!("(number * 2 + {part})");
        // 2026-11-01 00:00:00 UTC, and an event each 12.96 s
        let at = format!("1793491200 + intDiv({row} * 1296, 100)");
        let author = format!(
            "if({row} % 333 = 5 AND {row} < 199800, unhex('{}'), SHA256(toString({row} % 5000)))",
            quiet(0)
        );
        bodies(&db, &part.to_string(), 100_000, ["1", &author, &at, "[]"]).await;
        run(
            &db,
            &format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT created_at, id, \
                 arrayJoin(arrayConcat([if(intDiv(created_at, 2) % 2 = 0, 1, 9)], range(2, 9))), 'live', 0, \
                 fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events \
                 WHERE id IN (SELECT SHA256(concat('{part}', toString(number))) FROM numbers(100000))"
            ),
        )
        .await;
    }
    db
}

// Property: a small page whose match is rare takes no more statements than a large one: the first statement takes the
// rows of the page, the next one up to 500, and the batch is cut until its bodies and their sightings fit together. So
// ten authors with a tag that only their oldest event has give it in two reads of the locator, and an author on one
// relay its page. Source of truth: a direct query over `events` and `sightings`, and `system.query_log`, as admin.
#[tokio::test]
async fn rare_match_small_page() {
    let db = quiet_authors().await;
    let q = query(&db).await;
    let authors: Vec<String> = (0..10).map(quiet).collect();
    let expected = direct(&db, "tags = [['t', 'rare']]").await;
    assert_eq!(expected.len(), 1);
    for n in [1, 5, 20] {
        let f = filter(&format!(
            r##"{{"authors": [{}], "#t": ["rare"], "limit": {n}}}"##,
            quoted(&authors)
        ));
        let reads = Reads::from_now(&db).await;
        let page = q.events(&f, None, budget(340_000)).await.unwrap();
        assert!(page.next.is_none());
        assert_eq!(ids_of(page), expected, "limit {n}");
        let reads = reads.of(&db, "by_author").await;
        assert_eq!(reads.len(), 2, "limit {n}: {reads:?}");
    }

    let db = relay_month().await;
    let q = query(&db).await;
    let author = quiet(0);
    let expected = direct(
        &db,
        &format!("pubkey = unhex('{author}') AND id IN (SELECT id FROM sightings WHERE relay = 1)"),
    )
    .await;
    assert!((250..=350).contains(&expected.len()), "{}", expected.len());
    for n in [1, 20, 100] {
        let f = filter(&format!(
            r#"{{"authors": ["{author}"], "kinds": [1], "relay": "wss://r1.example.com", "limit": {n}}}"#
        ));
        let reads = Reads::from_now(&db).await;
        let page = q.events(&f, None, budget(1_000_000)).await.unwrap();
        assert!(page.next.is_some());
        assert_eq!(ids_of(page), expected[..n], "limit {n}");
        let reads = reads.so_far(&db).await;
        assert!(rows(&reads) <= 1_000_000, "limit {n}: {reads:?}");
    }
}
