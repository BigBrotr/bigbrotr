//! The tail of what arrives, which the relay follows: each event once, in the order of its batch, whatever the engine has
//! merged. The batches are written as rows.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_query::live::Lane;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::ops::rebuild::trim_arrivals;
use bigbrotr_store::testkit::TempDb;
use common::{A1, ANSWER, INS, T0, arrive, bodies, budget, database, query, run};

/// The number of the first batch, and the distance of two batches of collect.
const E0: u64 = 1_796_100_000_000;
const STEP: u64 = 2_000;

/// A batch and the id of an event of it.
type Arrived = (u64, String);

/// The rows of `by_arrival` whose stored body has `cond`, in the order of the walk, read by SQL from both tables.
async fn stored(db: &TempDb, cond: &str) -> Vec<Arrived> {
    db.clickhouse()
        .query(&format!(
            "SELECT DISTINCT a.epoch AS epoch, lower(hex(e.id)) AS id FROM by_arrival AS a \
             INNER JOIN (SELECT * FROM events FINAL) AS e ON hex(a.id8) = hex(substring(e.id, 1, 8)) AND a.kind = e.kind \
             AND a.created_at = e.created_at AND hex(a.pk4) = hex(substring(e.pubkey, 1, 4)) WHERE {cond} ORDER BY epoch, id"
        ))
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("{cond}: {e}"))
}

/// `n` events that arrive in the epoch `number`, acknowledged by `writer`.
async fn epoch_of(db: &TempDb, writer: &str, number: u64, n: u64) {
    let salt = format!("e{number}-");
    let at = format!("{T0} + number");
    bodies(db, &salt, n, ["1", &format!("unhex('{A1}')"), &at, "[]"]).await;
    let cond =
        format!("id IN (SELECT SHA256(concat('{salt}', toString(number))) FROM numbers({n}))");
    arrive(db, &number.to_string(), &cond).await;
    db.postgres()
        .execute(
            "UPDATE batch SET writer = $1 WHERE epoch = $2",
            &[&writer, &i64::try_from(number).unwrap()],
        )
        .await
        .unwrap();
}

// Property: the tail of the relay gives each event of the epochs of a lane once and in their order, in pages of any
// size, and none of the other lane or of an import; an epoch that one of these holds open below them delays nothing,
// with a `since` it gives the events created then or later alone, and reaches
// the same end; a tail whose position is older than the arrivals that are kept goes on at the first one. Source of
// truth: docs/spec/api.md#archive-relay ("The live tail"), and the epochs written here.
#[tokio::test]
async fn the_tail_waits_for_no_other_writer() {
    const WEEK: u64 = 604_800_000;
    let db = database().await;
    let q = query(&db).await;
    let start = E0 / WEEK * WEEK;
    let empty = q.arrivals_end(Lane::Live).await.unwrap();
    epoch_of(&db, "live", start - 5, 3).await;
    let old = q.arrivals_end(Lane::Live).await.unwrap();
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({start}, 'import:7'), ({start} + 1, 'bulk')"
        ))
        .await
        .unwrap();
    epoch_of(&db, "import:8", start + 2, 2).await;
    epoch_of(&db, "live", start + 3, 3).await;
    epoch_of(&db, "bulk", start + 4, 2).await;
    epoch_of(&db, "live", start + 5, 3).await;
    let tail_of = async |lane, since, mut at, bytes| {
        let mut ids = Vec::new();
        loop {
            let budget = budget(1_000_000);
            let read = q.arrived(lane, || since, at, bytes, budget).await.unwrap();
            ids.extend(read.events.iter().map(|e| hex::encode(e.id().0)));
            if read.at == at {
                assert_eq!(at, q.arrivals_end(lane).await.unwrap());
                return ids;
            }
            at = read.at;
        }
    };
    let tail = async |at, bytes| tail_of(Lane::Live, None, at, bytes).await;
    let ids = async |of: String| -> Vec<String> {
        let rows = stored(&db, &of).await;
        rows.into_iter().map(|(_, id)| id).collect()
    };
    let new = ids(format!("epoch IN ({}, {})", start + 3, start + 5)).await;
    assert_eq!(new.len(), 6);
    for bytes in [1, 1 << 20] {
        assert_eq!(tail(old, bytes).await, new);
    }
    let all = [ids(format!("epoch = {}", start - 5)).await, new.clone()].concat();
    assert_eq!(tail(empty, 1).await, all);
    // the lane with an open epoch below; its events were created at `T0` and one second later
    let of_bulk = ids(format!("epoch = {}", start + 4)).await;
    let later = ids(format!("epoch = {} AND e.created_at > {T0}", start + 4)).await;
    assert_eq!((of_bulk.len(), later.len()), (2, 1));
    for (since, want) in [
        (None, of_bulk.clone()),
        (Some(T0), of_bulk),
        (Some(T0 + 1), later),
        (Some(T0 + 2), vec![]),
    ] {
        assert_eq!(
            tail_of(Lane::Bulk, since, empty, 1).await,
            want,
            "{since:?}"
        );
    }
    let today = std::time::UNIX_EPOCH + Duration::from_millis(start + WEEK);
    assert_eq!(trim_arrivals(db.store(), 7, today).await.unwrap(), 1);
    for at in [empty, old] {
        assert_eq!(tail(at, 1).await, new);
    }
}

// Property: the tail says up to when it has given every event of its lane: the number of an epoch at its end, 1 before it in
// its middle; with nothing after it the time, or 1 before the number that the lane holds open, and never past that; the number
// of another writer does not hold it. Source of truth: docs/spec/flow.md#epoch-number (a number is taken before the first row
// is sent), and the epochs written here.
#[tokio::test]
async fn an_idle_tail_moves_with_the_time() {
    let db = database().await;
    let q = query(&db).await;
    let tail = async |at, bytes| {
        let budget = budget(1_000_000);
        let read = q.arrived(Lane::Live, || None, at, bytes, budget).await;
        let read = read.unwrap();
        (read.events.len(), read.at, read.whole_ms)
    };
    let open = async |sql: String| db.postgres().batch_execute(&sql).await.unwrap();
    let from_now = Wall.now_ms().cast_unsigned();
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    let (n, at, whole_ms) = tail(start, 1 << 20).await;
    assert_eq!((n, at), (0, start));
    assert!(whole_ms >= from_now, "{whole_ms}");

    epoch_of(&db, "live", E0, 2).await;
    let (n, middle, whole_ms) = tail(start, 1).await;
    assert_eq!((n, whole_ms), (1, E0 - 1));
    let (n, end, whole_ms) = tail(middle, 1 << 20).await;
    assert_eq!((n, whole_ms), (1, E0));
    open(format!(
        "INSERT INTO open_epoch VALUES ({E0} + 1, 'import:7'), ({E0} + 2, 'bulk')"
    ))
    .await;
    assert!(tail(end, 1).await.2 >= from_now);
    open(format!("INSERT INTO open_epoch VALUES ({E0} + 3, 'live')")).await;
    assert_eq!(tail(end, 1).await, (0, end, E0 + 2));
}

// Property: a limit of the engine does not stop the tail. While the bodies of a page are too large together for the memory
// of one statement, or read too many rows, the page gets smaller and each event comes once. Source of truth: the events
// written here: 200 of 100 kB, of which a statement with 50 MB cannot read half; then 40 authors in 20 granules, with a
// budget of 12.
#[tokio::test]
async fn a_limit_of_the_engine_does_not_stop_the_tail() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    let write = async |ids: &str, author: &str, content: &str, n: u64| {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, {author}, {} + number, SHA256(concat('{ids}', toString(number))), unhex(repeat('00', 64)), [], \
                 {content} AS c, length(c), 'full', {INS} FROM numbers({n})",
                E0 / 1_000
            ),
        )
        .await;
    };
    let tail = async |mut at, max: u64| {
        let mut ids = Vec::new();
        loop {
            let page = q.arrived(Lane::Live, || None, at, 1 << 20, budget(max));
            let page = page.await.unwrap();
            if page.at == at {
                return (at, ids);
            }
            ids.extend(page.events.iter().map(|e| hex::encode(e.id().0)));
            at = page.at;
        }
    };
    let one = format!("unhex('{A1}')");
    write("large", &one, "repeat('x', 100000)", 200).await;
    arrive(&db, &E0.to_string(), "1").await;
    let reader = db.reader().await;
    let limit = async |bytes: u64| {
        let sql = format!("ALTER USER {reader} MODIFY SETTINGS max_memory_usage = {bytes}");
        run(&db, &sql).await;
    };
    limit(50_000_000).await;
    let (at, ids) = tail(start, 1_000_000).await;
    let of = stored(&db, "1").await;
    assert_eq!(ids, of.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 200);

    limit(1_000_000_000).await;
    write("many", "SHA256(toString(number))", "'x'", 20 * 256).await;
    let few = "id IN (SELECT SHA256(concat('many', toString(number * 125))) FROM numbers(40))";
    arrive(&db, &(E0 + STEP).to_string(), few).await;
    let (_, ids) = tail(at, 12 * 256).await;
    let of = stored(&db, &format!("a.epoch = {}", E0 + STEP)).await;
    assert_eq!(ids, of.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 40);
}

// Property: the tail gives the body that a merge would keep, though no part is merged: an event once whose `lean` row came
// first, and none that the operator has lowered, though its `full` row is still there. Source of truth:
// docs/spec/data.md#events (the version rule, `lowered`), and the rows written here, each in a part of its own.
#[tokio::test]
async fn the_tail_takes_the_row_that_wins() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    run(&db, "SYSTEM STOP MERGES events").await;
    let mut ids = Vec::new();
    for (n, rows) in [
        [("full", 0), ("lean", 1)].as_slice(),
        &[("lean", 0), ("full", 0)],
        &[("full", 0), ("full", 0)],
        &[("lean", 0)],
    ]
    .iter()
    .enumerate()
    {
        let id = format!("{n:02x}").repeat(32);
        for (level, lowered) in *rows {
            let content = if *level == "full" { "x" } else { "" };
            run(
                &db,
                &format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day, lowered) \
                     VALUES (1, unhex('{A1}'), {T0}, unhex('{id}'), unhex(repeat('00', 64)), [], '{content}', 1, '{level}', {INS}, {lowered})"
                ),
            )
            .await;
        }
        ids.push(id);
    }
    arrive(&db, &E0.to_string(), "1").await;
    let page = q.arrived(Lane::Live, || None, start, 1 << 20, ANSWER).await;
    let page = page.unwrap();
    let got: Vec<String> = page.events.iter().map(|e| hex::encode(e.id().0)).collect();
    assert_eq!(got, ids[1..3]);
    assert_eq!(page.at, q.arrivals_end(Lane::Live).await.unwrap());
}

// Property: on any mix of rows whose parts are not merged the tail gives the ids that `FINAL` gives, in the order of
// arrival and each once: a poorer and a richer row of one id, two of one level with another insert day, a lowered row
// before and after a `full` one, a deleted row, versions that another one has replaced; new events beside
// some of the last hours and years, in pages that end by their rows or by their bytes. Source of truth: `events FINAL` and
// of the versions by SQL, over rows that a hash of their number makes.
#[tokio::test]
async fn the_tail_gives_what_a_merge_keeps() {
    const IDS: u64 = 1_500;
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    // No merge, but the mutation of a delete.
    let no_merge = "ALTER TABLE events MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1";
    run(&db, no_merge).await;
    let h = |of: &str| format!("cityHash64(number, '{of}')");
    for part in 0..6 {
        let level = h(&format!("level {part}"));
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day, lowered) \
             SELECT [1, 7, 0, 30023][{kind} % 4 + 1], SHA256(toString({author} % 40)), \
                    if({time} % 3 = 0, {now} - {time} % 630720000, {now} + 60 - {time} % 7200), SHA256(toString(number)), \
                    unhex(repeat('00', 64)), [['d', toString({author} % 3)]], \
                    if(l = 'full', repeat('x', {size} % 3000), ''), {size} % 3000, l, {INS} - {insert_day} % 3, \
                    {level} % 11 = 0 AS is_lowered \
             FROM (SELECT number, ['meta', 'lean', 'full', 'full', 'full'][{level} % 5 + 1] AS l FROM numbers({IDS})) \
             WHERE {there} % 3 = 0",
            now = E0 / 1_000,
            kind = h("kind"),
            author = h("author"),
            time = h("time"),
            size = h("size"),
            insert_day = h(&format!("insert_day {part}")),
            there = h(&format!("there {part}")),
        );
        run(&db, &sql).await;
    }
    run(
        &db,
        "DELETE FROM events WHERE cityHash64(id, 'gone') % 20 = 0 AND level = 'full'",
    )
    .await;
    let coordinate = "kind, pubkey, if(kind = 0, '', tags[1][2])";
    // a version dated more than two days after it came competes with none, and is not served
    let ahead = "created_at <= (toUInt64(insert_day) + 2) * 86400";
    let epoch = format!("{E0} + cityHash64(id, 'epoch') % 5 * {STEP}");
    arrive(&db, &epoch, "1").await;

    let of = stored(
        &db,
        &format!(
            "e.level = 'full' AND (e.kind NOT IN (0, 30023) OR (e.created_at, bitNot(e.id)) IN \
             (SELECT max((created_at, bitNot(id))) FROM events FINAL WHERE kind IN (0, 30023) AND {ahead} GROUP BY {coordinate}))"
        ),
    )
    .await;
    let of: Vec<String> = of.into_iter().map(|(_, id)| id).collect();
    assert!((400..1_000).contains(&of.len()), "{}", of.len());
    // the last one has no room for a read by the times
    for (bytes, budget) in [
        (1 << 20, ANSWER),
        (50_000, ANSWER),
        (1 << 20, budget(3_000)),
    ] {
        let (mut ids, mut at) = (Vec::new(), start);
        loop {
            let page = q.arrived(Lane::Live, || None, at, bytes, budget).await;
            let page = page.unwrap();
            if page.at == at {
                break;
            }
            ids.extend(page.events.iter().map(|e| hex::encode(e.id().0)));
            at = page.at;
        }
        assert_eq!(ids, of, "pages of {bytes} bytes, {budget:?}");
    }
}
