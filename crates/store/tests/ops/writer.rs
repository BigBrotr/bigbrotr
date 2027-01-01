//! A lowered row beside every later writer of its event (docs/spec/data.md#marked-level, "The lowered row"): the chain
//! of collect, an import and a second lowering. The rows are read with SQL written here.

use bigbrotr_core::{Event, KindPolicy, Level};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::testkit::{self, TempDb};

use super::doctor::DAY_MS;
use super::prune::{import, import_block};
use super::{SEAL_MS, W_MS, another_store, copy, received, relays};

/// `n` addressable events with each kind of tag that a level can drop.
fn events(n: u64) -> Vec<Event> {
    let tags = [["d", "a"], ["expiration", "9"], ["t", "topic"]];
    let of = |i| {
        signed(
            &keys()[0],
            1_736_000_000 + i,
            bigbrotr_core::Kind(30_023),
            tags.map(|t| t.map(str::to_owned).to_vec()).to_vec(),
            format!("text {i}"),
        )
    };
    (0..n).map(of).collect()
}

/// One row of `events`: level, content, the names of its tags, a signature that is not zeros, insert day, `lowered`.
type Row = (String, String, String, bool, u16, u8);

async fn rows(db: &TempDb, e: &Event, from: &str) -> Vec<Row> {
    let sql = format!(
        "SELECT toString(level), content, arrayStringConcat(arrayMap(t -> t[1], tags), ' '), sig != toFixedString('', 64), insert_day, lowered \
         FROM {from} WHERE id = unhex(?) ORDER BY ALL"
    );
    let query = db.clickhouse().query(&sql).bind(hex::encode(e.id.0));
    query.fetch_all().await.unwrap()
}

fn lowered(level: &str, insert_day: u16) -> Row {
    let (tags, sig) = match level {
        "meta" => ("d expiration", false),
        _ => ("d expiration t", true),
    };
    (
        level.to_owned(),
        String::new(),
        tags.to_owned(),
        sig,
        insert_day,
        1,
    )
}

async fn run(db: &TempDb, sql: &str) {
    db.clickhouse().query(sql).execute().await.unwrap();
}

/// An epoch with a full body of each of `events`, sealed `days` after the first one.
async fn repeat(db: &TempDb, number: u64, events: &[Event], seen: Seen, days: i64) {
    let relay = relays(db, 1).await[0];
    let mut epoch = testkit::epoch(number);
    for e in events {
        epoch.push(copy(e, relay, W_MS + days * DAY_MS), seen);
    }
    testkit::seal(&mut epoch, SEAL_MS + days * DAY_MS, W_MS + days * DAY_MS);
    db.writer().await.commit(&epoch).await.unwrap();
}

fn day(days: i64) -> u16 {
    u16::try_from(SEAL_MS / DAY_MS + days).unwrap()
}

// writer::lowered_row_wins. Property: an event lowered from `full` keeps its lowered row, with its first insert day, by
// `FINAL` and after the merge, whatever comes later: a full body with an earlier and one with a later insert day, as a
// writer that has not read the row leaves them, and an import of the full event. A copy whose key the chain reads
// writes neither a body nor a row of `lists`, so a tag that the lowering took out does not come back; a new event of the
// same epoch does. Source of truth: docs/spec/data.md#marked-level and #events (the version rule), the events sent
// here.
#[tokio::test]
async fn lowered_row_wins() {
    let db = TempDb::new().await;
    let events = events(3);
    let [lean, meta, new] = &events[..] else {
        panic!("three events")
    };
    repeat(&db, 1, &events[..2], Seen::New, 0).await;
    run(&db, "SYSTEM STOP MERGES events").await;
    db.lower_to(&[lean.id], Poorer::Lean).await;
    db.lower_to(&[meta.id], Poorer::Meta).await;
    // So each row of it from here on is of the chain.
    run(&db, "TRUNCATE TABLE lists").await;
    let want = [
        (lean, lowered("lean", day(0))),
        (meta, lowered("meta", day(0))),
    ];
    let stored = async |e| rows(&db, e, "events").await.len();

    repeat(&db, 2, &events, Seen::Unsure, 1).await;
    for (e, _) in &want {
        assert_eq!(stored(*e).await, 2, "the chain read the key: no third row");
    }
    let lists: Vec<(String, u64)> = db
        .clickhouse()
        .query("SELECT lower(hex(id4)), count() FROM lists GROUP BY id4")
        .fetch_all()
        .await
        .unwrap();
    // The pubkey, the kind, `d` and `t`: a tag of more than one letter is in no row.
    assert_eq!(lists, [(hex::encode(&new.id.0[..4]), 4)]);
    let copies: u64 = db
        .clickhouse()
        .query("SELECT uniqExact(id) FROM copy_changes")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copies, 3, "the copies are seen all the same");

    repeat(&db, 3, &events[..2], Seen::New, -3).await;
    repeat(&db, 4, &events[..2], Seen::New, 5).await;
    let importing = another_store(&db).await;
    let relay = relays(&db, 1).await[0];
    let mut writer = import(&db, &importing, std::num::NonZeroU16::MIN).await;
    writer
        .block(import_block(&events[..2], relay), |ack| {
            assert_eq!((ack.new, ack.richer), (0, 0));
            bigbrotr_store::writer::Checkpoint::default()
        })
        .await
        .unwrap();
    writer.finish().await.unwrap();
    for (e, row) in &want {
        assert_eq!(stored(*e).await, 4, "the two bodies that nothing held back");
        assert_eq!(
            rows(&db, e, "events FINAL").await,
            std::slice::from_ref(row)
        );
    }
    run(&db, "SYSTEM START MERGES events").await;
    run(&db, "OPTIMIZE TABLE events FINAL").await;
    for (e, row) in &want {
        assert_eq!(rows(&db, e, "events").await, std::slice::from_ref(row));
    }
}

// writer::lowered_poorest_wins. Property: of two lowered rows of one event the poorer one wins: `lean` then `meta`, and
// `meta` then `lean`, which writes nothing; an event stored at `meta` and lowered to `lean` stays at `meta`, for good.
// A second run of each copy writes no row, and no copy lowers a kind 5 or a kind 62, whatever the keys name. Source of
// truth: docs/spec/data.md#marked-level ("the lower of the stored level and `--to`", "Kinds 5 and 62 are never
// lowered").
#[tokio::test]
async fn lowered_poorest_wins() {
    let db = TempDb::new().await;
    let events = events(3);
    let [down, up, stored_meta] = &events[..] else {
        panic!("three events")
    };
    let requests = [5, 62].map(|kind| {
        signed(
            &keys()[0],
            1_736_000_000,
            bigbrotr_core::Kind(kind),
            vec![vec!["relay".to_owned(), "ALL_RELAYS".to_owned()]],
            String::new(),
        )
    });
    repeat(&db, 1, &events[..2], Seen::New, 0).await;
    let relay = relays(&db, 1).await[0];
    let mut epoch = testkit::epoch(2);
    let policy = KindPolicy::all(Level::Meta);
    epoch.push(received(stored_meta, relay, W_MS, &policy).0, Seen::New);
    for e in &requests {
        epoch.push(copy(e, relay, W_MS), Seen::New);
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
    run(&db, "SYSTEM STOP MERGES events").await;

    let ids: Vec<_> = requests.iter().map(|e| e.id).collect();
    for to in [Poorer::Lean, Poorer::Meta] {
        db.lower_to(&ids, to).await;
    }
    for (e, first, then) in [
        (down, Poorer::Lean, Poorer::Meta),
        (up, Poorer::Meta, Poorer::Lean),
        (stored_meta, Poorer::Lean, Poorer::Lean),
    ] {
        for to in [first, first, then, then] {
            db.lower_to(&[e.id], to).await;
        }
        assert_eq!(
            rows(&db, e, "events FINAL").await,
            [lowered("meta", day(0))]
        );
    }
    // The stored row, and one row for each lowering that took something.
    for (e, n) in [(down, 3), (up, 2), (stored_meta, 2)] {
        assert_eq!(rows(&db, e, "events").await.len(), n);
    }
    for e in &requests {
        assert_eq!(rows(&db, e, "events").await.len(), 1);
    }
}
