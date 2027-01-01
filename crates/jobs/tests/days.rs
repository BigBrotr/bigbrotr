//! What the job of a day keeps of the record: the kinds of each author, the current version of each coordinate, the
//! requests to delete, the lists over time and the counts of each key. One made record of two days, with its answers by hand.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild;
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Full;
use bigbrotr_store::testkit::TempDb;

const DAY: u64 = 86_400;
/// The first insert day, 2026-12-09, and its first second.
const D: u64 = 20_796;
const T: u64 = D * DAY;
/// The most rows of a slice: less than the record has, and than one second of it, which is cut by its ids.
const K: u64 = 3;

/// An event of the made record: the insert day of its body, its kind, its author, `created_at`, its id, its tags, and each
/// relay that had it, from which second on.
struct Ev(
    u64,
    u16,
    &'static str,
    u64,
    &'static str,
    &'static str,
    &'static [(u32, u64)],
);

const A: &str = "aa";
const B: &str = "bb";
const C: &str = "cc";

/// Relay 3 is an alias of relay 1, and 4 the relay that stands for an import.
const RECORD: &[Ev] = &[
    Ev(
        D,
        1,
        A,
        T + 100,
        "01",
        "[]",
        &[(1, T + 101), (2, T + DAY + 5)],
    ),
    Ev(
        D,
        1,
        B,
        T + 200,
        "02",
        "[['e', repeat('01', 32)]]",
        &[(1, T + 201)],
    ),
    Ev(D, 0, A, T + 300, "03", "[]", &[(2, T + 301)]),
    Ev(
        D,
        3,
        A,
        T + 400,
        "04",
        "[['p', repeat('bb', 32)], ['p', repeat('cc', 32)], ['p', 'no key']]",
        &[(1, T + 401)],
    ),
    Ev(
        D,
        10002,
        A,
        T + 500,
        "05",
        "[['r', 'wss://W.example/', 'write'], ['r', 'wss://r.example', 'read'], ['r', 'no url']]",
        &[(1, T + 501)],
    ),
    Ev(
        D,
        7,
        B,
        T + 600,
        "06",
        "[['p', repeat('aa', 32)]]",
        &[(1, T + 601)],
    ),
    Ev(D, 30023, A, T + 700, "07", "[['d', 'x']]", &[(3, T + 701)]),
    // dated three days after it came: it is no current version
    Ev(D, 0, C, T + 3 * DAY, "08", "[]", &[(1, T + 801)]),
    Ev(
        D + 1,
        0,
        A,
        T + DAY + 100,
        "09",
        "[]",
        &[(1, T + DAY + 101)],
    ),
    Ev(
        D + 1,
        3,
        A,
        T + DAY + 200,
        "0a",
        "[['p', repeat('cc', 32)]]",
        &[(1, T + DAY + 201)],
    ),
    Ev(
        D + 1,
        5,
        A,
        T + DAY + 300,
        "0b",
        "[['e', repeat('01', 32)], ['a', concat('30023:', repeat('aa', 32), ':x')], ['e', 'no id']]",
        &[(1, T + DAY + 301)],
    ),
    Ev(
        D + 1,
        1984,
        C,
        T + DAY + 400,
        "0c",
        "[['p', repeat('aa', 32)]]",
        &[(1, T + DAY + 401)],
    ),
    Ev(
        D + 1,
        62,
        C,
        T + DAY + 500,
        "0d",
        "[['relay', 'ALL_RELAYS']]",
        &[(1, T + DAY + 501)],
    ),
    // two versions of one second: the lowest id wins, in whatever slice it is
    Ev(
        D + 1,
        10000,
        B,
        T + DAY + 600,
        "0f",
        "[['p', repeat('aa', 32)]]",
        &[(1, T + DAY + 601)],
    ),
    Ev(
        D + 1,
        10000,
        B,
        T + DAY + 600,
        "0e",
        "[['p', repeat('cc', 32)]]",
        &[(1, T + DAY + 601)],
    ),
    // of a file, years old
    Ev(
        D + 1,
        1,
        B,
        1_600_000_000,
        "10",
        "[]",
        &[(4, 1_600_000_000)],
    ),
];

/// Each table that a day fills, with the statement that reads it, times as seconds from `T`, and its rows after the first
/// day and after the second.
fn answers() -> Vec<(&'static str, String, [Vec<&'static str>; 2])> {
    let at = |column: &str| {
        format!("if({column} = 18446744073709551615, 'open', toString(toInt64({column}) - {T}))")
    };
    let key = |column: &str| format!("lower(hex(substring({column}, 1, 1)))");
    vec![
        (
            "author_kind",
            format!(
                "SELECT {}, kind, sum(n), min(toInt64(first_ca) - {T}), max(toInt64(last_ca) - {T}), min(first_insert_day) - {D} \
                 FROM author_kind GROUP BY pubkey, kind ORDER BY pubkey, kind",
                key("pubkey")
            ),
            [
                vec![
                    "aa 0 1 300 300 0",
                    "aa 1 1 100 100 0",
                    "aa 3 1 400 400 0",
                    "aa 10002 1 500 500 0",
                    "aa 30023 1 700 700 0",
                    "bb 1 1 200 200 0",
                    "bb 7 1 600 600 0",
                    "cc 0 1 259200 259200 0",
                ],
                vec![
                    "aa 0 2 300 86500 0",
                    "aa 1 1 100 100 0",
                    "aa 3 2 400 86600 0",
                    "aa 5 1 86700 86700 1",
                    "aa 10002 1 500 500 0",
                    "aa 30023 1 700 700 0",
                    "bb 1 2 -196774400 200 0",
                    "bb 7 1 600 600 0",
                    "bb 10000 2 87000 87000 1",
                    "cc 0 1 259200 259200 0",
                    "cc 62 1 86900 86900 1",
                    "cc 1984 1 86800 86800 1",
                ],
            ],
        ),
        (
            "current",
            format!(
                "SELECT kind, {}, d, toInt64(max(w).1) - {T}, lower(hex(substring(bitNot(max(w).2), 1, 1))), sum(versions) \
                 FROM current GROUP BY kind, pubkey, d ORDER BY kind, pubkey, d",
                key("pubkey")
            ),
            [
                vec![
                    "0 aa  300 03 1",
                    "3 aa  400 04 1",
                    "10002 aa  500 05 1",
                    "30023 aa x 700 07 1",
                ],
                vec![
                    "0 aa  86500 09 2",
                    "3 aa  86600 0a 2",
                    "10000 bb  87000 0e 2",
                    "10002 aa  500 05 1",
                    "30023 aa x 700 07 1",
                ],
            ],
        ),
        (
            "deletion",
            format!(
                "SELECT tk, if(tk = 'a', substring(target, 1, 8), {}), {}, scope, toInt64(max(del_ca)) - {T} \
                 FROM deletion GROUP BY tk, target, author, scope ORDER BY tk, target",
                key("target"),
                key("author")
            ),
            [
                Vec::new(),
                vec!["e 01 aa  86700", "a 30023:aa aa  86700", "v cc cc  86900"],
            ],
        ),
        (
            "list_span",
            format!(
                "SELECT kind, {}, {}, toInt64(valid_from) - {T}, {}, {}, tags_known FROM list_span FINAL WHERE is_void = 0 \
                 ORDER BY kind, target, author, valid_from, list",
                key("target"),
                key("author"),
                key("list"),
                at("valid_to")
            ),
            [
                vec![
                    "3 00 aa 400 04 open 1",
                    "3 bb aa 400 04 open 1",
                    "3 cc aa 400 04 open 1",
                ],
                vec![
                    "3 00 aa 400 04 86600 1",
                    "3 00 aa 86600 0a open 1",
                    "3 bb aa 400 04 86600 1",
                    "3 cc aa 400 04 open 1",
                    "10000 00 bb 87000 0e open 1",
                    "10000 00 bb 87000 0f 87000 1",
                    "10000 aa bb 87000 0f 87000 1",
                    "10000 cc bb 87000 0e open 1",
                ],
            ],
        ),
        (
            "write_relay_span",
            format!(
                "SELECT {}, url, marker, toInt64(valid_from) - {T}, {} FROM write_relay_span FINAL ORDER BY pubkey, url, marker",
                key("pubkey"),
                at("valid_to")
            ),
            [
                vec![
                    "aa   500 open",
                    "aa wss://r.example read 500 open",
                    "aa wss://w.example write 500 open",
                ],
                vec![
                    "aa   500 open",
                    "aa wss://r.example read 500 open",
                    "aa wss://w.example write 500 open",
                ],
            ],
        ),
        (
            "author_counts",
            format!(
                "SELECT {}, {}, sum(posts), sum(replies), sum(reactions_recd), sum(reports_recd), sum(reports_sent) \
                 FROM author_counts FINAL GROUP BY pubkey ORDER BY pubkey",
                key("pubkey"),
                at("min(first_ca)")
            ),
            [
                vec![
                    "aa 100 1 0 1 0 0",
                    "bb 200 0 1 0 0 0",
                    "cc 259200 0 0 0 0 0",
                ],
                vec![
                    "aa 100 1 0 1 1 0",
                    "bb -196774400 1 1 0 0 0",
                    "cc 86800 0 0 0 0 1",
                ],
            ],
        ),
    ]
}

/// A migrated pair with the four relays, on which collect stopped well: each day before now is closed.
async fn database() -> TempDb {
    let db = TempDb::without_fsync().await;
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'wss://b.example', 'clearnet', 2), (3, 'wss://alias.example', 'clearnet', 3), (4, 'import:corpus', 'import', 0)",
        "INSERT INTO relay_of_url VALUES (3, 1, 1, now64(3), 'alias-test')",
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'",
        &format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ] {
        ch(&db, sql).await;
    }
    pg(&db, "UPDATE collect_stop SET clean = true").await;
    db
}

async fn ch(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn pg(db: &TempDb, sql: &str) {
    let done = db.postgres().batch_execute(sql).await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Writes what came on the insert day `day`: the bodies, each first time on a relay, and the epoch that holds them.
async fn arrives(db: &TempDb, day: u64) {
    for Ev(_, kind, author, at, id, tags, _) in RECORD.iter().filter(|e| e.0 == day) {
        ch(
            db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, tags, level, insert_day) \
                 VALUES ({kind}, unhex(repeat('{author}', 32)), {at}, unhex(repeat('{id}', 32)), {tags}, 'full', {day})"
            ),
        )
        .await;
    }
    for Ev(body, kind, _, at, id, _, relays) in RECORD {
        for (relay, noticed) in *relays {
            let (method, of) = if *relay == 4 {
                ("import", 1)
            } else {
                ("live", 0)
            };
            // a file says when it saw an event, and is read on the day of its bodies
            let came = if *relay == 4 { *body } else { noticed / DAY };
            if came == day {
                ch(
                    db,
                    &format!(
                        "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, first, kind) \
                         VALUES ({at}, unhex(repeat('{id}', 32)), {relay}, '{method}', {of}, ({day}, toDateTime64({noticed}, 3, 'UTC'), ''), {kind})"
                    ),
                )
                .await;
            }
        }
    }
    pg(
        db,
        &format!(
            "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES ({day}, 'live', now(), {day}, 9, 1), \
             (1000000 + {day}, 'bulk', now(), {day}, 0, 1)"
        ),
    )
    .await;
}

/// 00:15 UTC on the day after `day`.
fn after(day: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs((day + 1) * DAY + 900)
}

/// What maintain does for these tables at `now`: the ones that need it are counted from nothing, the others get their days.
async fn maintain(db: &TempDb, now: SystemTime) {
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        full: Full::Waits,
    };
    if let Some(done) = Box::pin(rebuild::trigger(job, now, K)).await.unwrap() {
        assert!(done.failed.is_empty() && done.beside.is_empty(), "{done:?}");
    }
    // The lock of a run that was killed can still stand for a moment.
    let done = loop {
        if let Some(done) = Box::pin(day::run(job, now, K)).await.unwrap() {
            break done;
        }
    };
    assert!(done.failed.is_empty() && !done.waits, "{done:?}");
}

/// Every table has the rows of `answers` for the day `n`, and every row is behind its checkpoint.
async fn holds(db: &TempDb, n: usize, when: &str) {
    for (table, sql, want) in answers() {
        let mut read = db
            .clickhouse()
            .query_raw(&sql)
            .fetch_bytes("TSVRaw")
            .unwrap();
        let read = read
            .collect()
            .await
            .unwrap_or_else(|e| panic!("{table}: {e}"));
        let read = String::from_utf8(read.to_vec()).unwrap().replace('\t', " ");
        assert_eq!(read.lines().collect::<Vec<_>>(), want[n], "{table}, {when}");
        let sql = "SELECT done_insert_day, state::text FROM derived WHERE tbl = $1";
        let row = db.postgres().query_one(sql, &[&table]).await.unwrap();
        let (day, state): (i32, String) = (row.get(0), row.get(1));
        assert_eq!(
            (u64::try_from(day).unwrap(), state.as_str()),
            (D + u64::try_from(n).unwrap(), "ok"),
            "{table}, {when}"
        );
    }
}

// Property: each table has what the record of the closed days says, whether the days came one by one, or all were counted from
// nothing. Source of truth: the answers by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_day_adds_what_the_whole_record_says() {
    let db = database().await;
    let _collect = db.collect().await;
    arrives(&db, D).await;
    maintain(&db, after(D)).await;
    holds(&db, 0, "the first day").await;
    arrives(&db, D + 1).await;
    maintain(&db, after(D + 1)).await;
    holds(&db, 1, "the second day").await;
    maintain(&db, after(D + 1)).await;
    holds(&db, 1, "the second day again").await;

    pg(&db, "UPDATE derived SET state = 'rebuilding'").await;
    maintain(&db, after(D + 1)).await;
    holds(&db, 1, "from nothing").await;
}

// Property: a job that stops at any place counts no day twice and leaves none out: the next run ends it. It stops once
// while it fills the working tables, and then before each write of a checkpoint: there the rows of a table are in place and
// its checkpoint says another thing. Source of truth: the answers by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_loses_no_day_and_counts_none_twice() {
    let db = database().await;
    let _collect = db.collect().await;
    let checkpoints = async || -> String {
        let sql = "SELECT string_agg(concat_ws(' ', tbl, state, done_insert_day), ',' ORDER BY tbl) FROM derived";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    arrives(&db, D).await;
    maintain(&db, after(D)).await;
    arrives(&db, D + 1).await;
    let (mut waits, mut stops) = (0, BTreeSet::new());
    loop {
        let steps = db.steps().await;
        let mut run = Box::pin(maintain(&db, after(D + 1)));
        let place = steps.until(run.as_mut(), async || {
            waits += 1;
            waits == 3 || steps.is_checkpoint().await && stops.insert(checkpoints().await)
        });
        let done = place.await;
        drop(run);
        steps.free().await;
        if done.is_some() {
            break;
        }
    }
    assert!(stops.len() > 8, "{stops:?}");
    holds(&db, 1, "after the stops").await;
}
