use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::{Access, Event, Method, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::doctor::{Day, closed_days};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::writer::{Block, BlockAck, Checkpoint, ImportWriter, PresenceChange, Writer};
use bigbrotr_store::{Error, Store};
use serde_json::json;

use crate::chain_common::*;
use crate::epoch::{open_rows, session};

const RUN: NonZeroU16 = NonZeroU16::new(7).unwrap();

/// The writer of `run`, whose blocks are sealed at `SEAL_MS`.
async fn import(db: &TempDb, store: &Store, run: NonZeroU16) -> ImportWriter {
    // As the sequence gave it.
    let given = format!("SELECT setval('import_id', {run})");
    db.postgres().batch_execute(&given).await.unwrap();
    let writer = store.import(run, &Checkpoint::new()).await.unwrap();
    writer.with_clock(Arc::new(Manual::new(SEAL_MS)))
}

async fn writes(run: &mut ImportWriter, block: Block, row: u64) -> Result<BlockAck, Error> {
    run.block(block, |_| reads(row), |_| ()).await
}

/// The progress of a source of which `row` rows were read.
fn reads(row: u64) -> Checkpoint {
    Checkpoint::from_iter([("row".to_owned(), json!(row))])
}

/// What a source says of `e` on a relay; it has read it with a method of its own.
fn copy_of(e: &Event, noticed_ms: i64) -> PresenceChange {
    PresenceChange {
        created_at: e.created_at,
        id: e.id,
        kind: e.kind,
        pubkey: Some(e.pubkey),
        seq: 0,
        method: Method::Req,
        noticed_ms,
    }
}

/// Each of `events` with a copy on `relay`, noticed at 1 s.
fn block(events: &[Event], relay: RelayId) -> Block {
    let mut block = Block::default();
    for e in events {
        block.push_body(&known_copy(e, relay, 1));
        block.push_change(copy_of(e, 1_000), relay, Access::Anon);
    }
    block
}

/// An epoch of collect sealed at `sealed_ms`; its number.
async fn collected(writer: &mut Writer, events: &[Event], relay: RelayId, sealed_ms: i64) -> u64 {
    let mut epoch = testkit::epoch(0);
    for e in events {
        epoch.push(known_copy(e, relay, 1), Seen::Unsure);
    }
    testkit::seal(&mut epoch, sealed_ms, sealed_ms);
    testkit::commit(writer, &mut epoch).await.unwrap().epoch
}

/// `(number, the start of the id)` of each event, in the order of the walk by arrival.
async fn arrivals(db: &TempDb) -> Vec<(u64, String)> {
    let sql = "SELECT epoch, lower(hex(id8)) FROM by_arrival FINAL ORDER BY epoch, id8";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

fn arrived(number: u64, events: &[Event]) -> Vec<(u64, String)> {
    let ids = events.iter().map(|e| hex::encode(&e.id.0[..8]));
    let mut rows: Vec<_> = ids.map(|id| (number, id)).collect();
    rows.sort();
    rows
}

/// How many rows of `table` are of one of `events`; without `FINAL` those that wait for a merge too.
async fn rows_of(db: &TempDb, table: &str, events: &[Event]) -> u64 {
    let ids = events.iter().map(|e| format!("unhex('{}')", id_hex(e)));
    let ids = Vec::from_iter(ids).join(", ");
    ch_count(
        db,
        &format!("SELECT count() FROM {table} WHERE id IN ({ids})"),
    )
    .await
}

/// A tick of the worker for the imports that stopped; what it closed.
async fn tick(db: &TempDb) -> u64 {
    let now = UNIX_EPOCH + Duration::from_millis(SEAL_MS.unsigned_abs());
    let freed = db.store().free_stopped_writers(now).await.unwrap();
    freed.into_iter().map(|(_, n)| n.unwrap()).sum()
}

/// The ticks of the worker until the import `RUN` has nothing open: a statement of a dead process can run for a while.
async fn worker_goes_on(db: &TempDb) {
    while !open_rows(db).await.is_empty() {
        tick(db).await;
    }
}

// Property: a block writes each event that the record has not, and each copy that the source names, as an import: the
// lowest and the highest time, with and without a login, one of an event that is here already. An event twice is one. The
// job row says how far the source was read, and nobody else writes the import meanwhile. The same block again adds nothing,
// also when the import is done and begins again. Source of truth: the block, read back with the SQL of this test.
#[tokio::test]
async fn a_block_writes_what_the_source_says() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 2).await;
    let events = synthetic(4);
    let live = collected(
        &mut db.writer().await,
        &events[..1],
        relay[0],
        SEAL_MS - 1_000,
    )
    .await;
    let seen = [
        (0, 1, Access::Anon, 0),
        (1, 0, Access::Auth, 1_700_000_000_123),
        (1, 1, Access::Anon, 1),
        (2, 0, Access::Anon, 9_999_999_999_999),
        (3, 1, Access::Auth, 3),
    ];
    let all = || {
        let mut block = Block::default();
        for e in events.iter().chain([&events[1]]) {
            block.push_body(&known_copy(e, relay[0], 1));
        }
        for (e, r, access, ms) in seen {
            block.push_change(copy_of(&events[e], ms), relay[r], access);
        }
        block
    };
    let mut run = import(&db, db.store(), RUN).await;
    let busy = db.store().import(RUN, &Checkpoint::new()).await;
    assert!(matches!(busy, Err(Error::Import { run: RUN, .. })));
    let ack = writes(&mut run, all(), 5).await.unwrap();
    assert_eq!((ack.new, ack.not_kept, ack.copies), (3, 0, 5));
    let job = async || -> (String, String) {
        let sql =
            "SELECT state, (checkpoint - 'started_ms')::text FROM job WHERE name = 'import:7'";
        let row = db.postgres().query_one(sql, &[]).await.unwrap();
        (row.get(0), row.get(1))
    };
    let at = |state: &str| (state.to_owned(), r#"{"new": 3, "row": 5}"#.to_owned());
    assert_eq!(job().await, at("running"));
    assert_eq!(writes(&mut run, all(), 5).await.unwrap().new, 0);
    run.finish().await.unwrap();
    assert_eq!(job().await, at("done"));
    let mut again = import(&db, db.store(), RUN).await;
    assert_eq!(writes(&mut again, all(), 5).await.unwrap().new, 0);

    type Body = (String, u64, u16, String, String, u32, String, u16);
    let sql = "SELECT lower(hex(id)), created_at, kind, lower(hex(sig)), content, content_len, toJSONString(tags), \
                 insert_day FROM events FINAL";
    let mut bodies: Vec<Body> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    bodies.sort();
    let body = |e: &Event| {
        let tags = serde_json::to_string(&e.tags).unwrap();
        let (sig, len) = (hex::encode(e.sig), u32::try_from(e.content.len()).unwrap());
        (
            hex::encode(e.id.0),
            e.created_at,
            e.kind.0,
            sig,
            e.content.clone(),
            len,
            tags,
            SEAL_DAY,
        )
    };
    let mut want: Vec<Body> = events.iter().map(body).collect();
    want.sort();
    assert_eq!(bodies, want);

    type CopyOf = (String, u32, u16, String, bool, i64);
    let sql = "SELECT lower(hex(id)), relay_url_id, change_number, toString(method), with_auth, \
                 toUnixTimestamp64Milli(noticed_at) FROM copy_changes FINAL WHERE import_id = 7";
    let mut copies: Vec<CopyOf> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    copies.sort();
    let copy = |(e, r, access, ms): (usize, usize, Access, i64)| {
        let method = "import".to_owned();
        (
            hex::encode(events[e].id.0),
            relay[r].0,
            0,
            method,
            access == Access::Auth,
            ms,
        )
    };
    let mut want: Vec<CopyOf> = seen.into_iter().map(copy).collect();
    want.sort();
    assert_eq!(copies, want);

    let want = [
        arrived(live, &events[..1]),
        arrived(ack.epoch, &events[1..]),
    ];
    assert_eq!(arrivals(&db).await, want.concat());
    assert_eq!(open_rows(&db).await, []);
    assert_eq!(broken(&db).await, []);
}

// Property: a block that a stop cut at any table is whole again, whoever finishes it, the import itself or the worker: each
// event once with its copy and the rows that lead to it. The import reads the block again, and says then that its events are
// new. What the tray had not taken is not here before that. Source of truth: the blocks of this test.
#[tokio::test]
async fn a_block_that_a_stop_cut_is_whole_whoever_goes_on() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let role = db.store_as("collect").await;
    let events = synthetic(40);
    let mut blocks = events.chunks(4);
    for table in ["tray_events", "by_arrival", "events", "copy_changes", "ids"] {
        for by_worker in [true, false] {
            let name = format!("{table}, by the worker: {by_worker}");
            let of = blocks.next().unwrap();
            let mut run = import(&db, &role, RUN).await;
            refuse(&db, table).await;
            let cut = writes(&mut run, block(of, relay), 1).await;
            assert!(
                matches!(cut, Err(Error::ClickHouse { .. })),
                "{name}: {cut:?}"
            );
            let later = writes(&mut run, block(of, relay), 1).await;
            assert!(
                matches!(later, Err(Error::Import { .. })),
                "{name}: {later:?}"
            );
            drop(run);
            allow(&db, table).await;
            if by_worker {
                worker_goes_on(&db).await;
            }
            let mut run = import(&db, &role, RUN).await;
            assert_eq!(open_rows(&db).await, [], "{name}");
            let is_whole = if table == "tray_events" { 0 } else { 4 };
            for of_record in ["events FINAL", "copy_changes FINAL"] {
                assert_eq!(
                    rows_of(&db, of_record, of).await,
                    is_whole,
                    "{name}: {of_record}"
                );
            }
            let ack = writes(&mut run, block(of, relay), 1).await.unwrap();
            assert_eq!(ack.new, 4, "{name}");
            run.finish().await.unwrap();
        }
    }
    assert_eq!(arrivals(&db).await.len(), 40);
    assert_eq!(broken(&db).await, []);
}

// Property: what a call of the disk can have lost is written again before the block is acknowledged, whole and under its
// number, whichever of the three calls failed; what an earlier one covered is not. Source of truth: the rows before a merge,
// and the calls that this test answers.
#[tokio::test]
async fn a_block_goes_out_again_when_the_disk_refuses() {
    let mut db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let bad = Arc::new(AtomicU32::new(0));
    let calls = Arc::clone(&bad);
    db.sync_with(move || {
        let left = calls.load(Ordering::SeqCst);
        calls.store(left.saturating_sub(1), Ordering::SeqCst);
        match left {
            1 => Err("a test disk that fails".to_owned()),
            _ => Ok(()),
        }
    });
    let tables = ["tray_events", "events", "copy_changes"];
    for table in tables {
        let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let mut run = import(&db, db.store(), RUN).await;
    let events = synthetic(9);
    for (of, failed) in events.chunks(3).zip(1..) {
        bad.store(failed, Ordering::SeqCst);
        let ack = writes(&mut run, block(of, relay), 1).await.unwrap();
        assert_eq!(ack.new, 3, "call {failed}");
        for (table, call) in tables.into_iter().zip(1..) {
            let times = if call <= failed { 2 } else { 1 };
            assert_eq!(
                rows_of(&db, table, of).await,
                3 * times,
                "call {failed}: {table}"
            );
        }
    }
    assert_eq!(arrivals(&db).await.len(), 9);
}

// Property: a power cut in a call takes what that call was for, and no copy is left of an event that went with it: an id
// with a copy is known for ever, and nobody would ask for its event again. From the second call on the tray has the block,
// and the worker makes it whole. Source of truth: the tables that this test empties, as the cut does.
#[tokio::test]
async fn a_power_cut_leaves_no_copy_without_its_event() {
    const OF_A_CALL: [&[&str]; 3] = [
        &["tray_copy_changes", "tray_events"],
        &["by_arrival", "events", "lists"],
        &["copy_changes", "ids"],
    ];
    for (nth, lost) in (1..).zip(OF_A_CALL) {
        let mut db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let (answer, answers) = std::sync::mpsc::channel::<Result<(), String>>();
        let calls = Arc::new(AtomicU32::new(0));
        let called = Arc::clone(&calls);
        db.sync_with(move || {
            called.fetch_add(1, Ordering::SeqCst);
            answers.recv().unwrap_or(Ok(()))
        });
        let mut run = import(&db, db.store(), RUN).await;
        let of = block(&synthetic(6), relay);
        let task = tokio::spawn(async move { writes(&mut run, of, 1).await.map(drop) });
        for call in 1..=nth {
            while calls.load(Ordering::SeqCst) < call {
                assert!(!task.is_finished(), "call {nth}");
                tokio::task::yield_now().await;
            }
            if call < nth {
                answer.send(Ok(())).unwrap();
            }
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        for table in lost {
            let sql = format!("TRUNCATE TABLE {table}");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        drop(answer);
        worker_goes_on(&db).await;
        let whole = if nth == 1 { 0 } else { 6 };
        for table in ["events", "copy_changes"] {
            let rows = ch_count(&db, &format!("SELECT count() FROM {table} FINAL")).await;
            assert_eq!(rows, whole, "call {nth}: {table}");
        }
        assert_eq!(broken(&db).await, [], "call {nth}");
    }
}

// Property: live waits for no disk, so it counts on no event that an import has not put there yet: a power cut could take
// the event and leave the copy of live. Such a copy goes in with its event. Source of truth: the walk by arrival, which has
// a row for each event that a writer wrote.
#[tokio::test]
async fn live_counts_on_no_event_of_an_open_block() {
    let mut db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let (answer, answers) = std::sync::mpsc::channel::<Result<(), String>>();
    let calls = Arc::new(AtomicU32::new(0));
    let called = Arc::clone(&calls);
    db.sync_with(move || {
        called.fetch_add(1, Ordering::SeqCst);
        answers.recv().unwrap_or(Ok(()))
    });
    let events = synthetic(4);
    let mut run = import(&db, db.store(), RUN).await;
    for _ in 0..4 {
        answer.send(Ok(())).unwrap();
    }
    writes(&mut run, block(&events[..2], relays[0]), 1)
        .await
        .unwrap();
    let open = block(&events[2..], relays[0]);
    let task = tokio::spawn(async move { writes(&mut run, open, 2).await.map(drop) });
    while calls.load(Ordering::SeqCst) < 5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 4);
    let mut live = db.writers().await.live;
    let number = collected(&mut live, &events, relays[1], SEAL_MS).await;
    let of_live = arrivals(&db)
        .await
        .into_iter()
        .filter(|(n, _)| *n == number);
    assert_eq!(Vec::from_iter(of_live), arrived(number, &events[2..]));
    drop(answer);
    task.await.unwrap().unwrap();
}

// Property: while a block is open, the day on which it was sealed is open, and the walk by arrival ends below its number,
// whoever writes above it meanwhile; then the walk gives both in the order of their numbers. Also when the clock of collect
// was ahead, so that the number of the block is of the next day. Source of truth: the clocks that are set here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_block_holds_its_day_and_the_walk() {
    let day = Day::from(SEAL_DAY);
    let next_day = SEAL_MS + 5_100;
    for ahead_ms in [-1_000, 1_000] {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = synthetic(3);
        let mut collect = db.writer().await;
        let sealed = SEAL_MS + ahead_ms;
        let before = collected(&mut collect, &events[..1], relay, sealed).await;
        let mut run = import(&db, db.store(), RUN).await;
        let held = format!("id = unhex('{}')", id_hex(&events[1]));
        let release = hold_inserts(&db, "events", &held).await;
        let first = block(&events[1..2], relay);
        let task = tokio::spawn(async move { writes(&mut run, first, 1).await.unwrap().epoch });
        while ch_count(&db, "SELECT count() FROM by_arrival").await < 2 {
            assert!(!task.is_finished(), "the block was not held");
        }
        let after = collected(&mut collect, &events[2..], relay, next_day).await;
        db.postgres()
            .batch_execute("UPDATE collect_stop SET clean = true")
            .await
            .unwrap();
        let end = async || open_epoch::end_of_walk(db.postgres()).await.unwrap();
        let closed = async || closed_days(db.store(), day + 1).await.unwrap();
        assert!(!task.is_finished(), "the block was not held");
        let open = u64::try_from(open_rows(&db).await[0].0).unwrap();
        assert!(before < open && open < after);
        assert_eq!(end().await, Some(open - 1));
        assert_eq!(closed().await, Vec::<Day>::new());
        drop(release);
        assert_eq!(task.await.unwrap(), open);
        assert_eq!((end().await, closed().await), (Some(after), vec![day]));
        let all = [(before, 0), (open, 1), (after, 2)];
        let all = all.map(|(n, e)| arrived(n, &events[e..=e]));
        assert_eq!(arrivals(&db).await, all.concat());
    }
}

// Property: the worker closes what a stopped import left open, and nothing while a process has the lock of the import or an
// insert of it still runs; an import that goes on waits for that insert too. One that fails hides no other. Source of truth:
// the rows, the lock and the insert of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_import_is_closed_once_it_is_over() {
    let db = TempDb::without_fsync().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:7'), (12, 'import:7'), (13, 'import:8'), (14, 'import:9'), \
               (15, 'import:10'); \
             INSERT INTO job (name, state) VALUES ('import:7', 'running'), ('import:8', 'done'), ('import:9', 'running'), \
               ('import:10', 'running'); \
             CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
               $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
             CREATE TRIGGER refuse BEFORE DELETE ON open_epoch FOR EACH ROW WHEN (OLD.writer = 'import:10') \
               EXECUTE FUNCTION refuse()",
        )
        .await
        .unwrap();
    let holder = session(&db).await;
    let lock = |does: &str| format!("SELECT pg_advisory_{does}(hashtext('import:7')::bigint)");
    holder.batch_execute(&lock("lock")).await.unwrap();
    let release = hold_inserts(&db, "hosts", "1").await;
    let id = format!("import:{}:9:0:{}", db.name(), token(&db).await);
    let insert = db.clickhouse().query("INSERT INTO hosts (id) SELECT 1");
    let insert = insert.with_setting("query_id", id.as_str());
    let last = tokio::spawn(async move { insert.execute().await.unwrap() });
    until_running(&db, &id, &last).await;

    let of = |run| BodyWriter::Import(NonZeroU16::new(run).unwrap());
    let closes = async || {
        let freed = db.store().free_stopped_writers(UNIX_EPOCH).await.unwrap();
        let (failed, freed): (Vec<_>, Vec<_>) = freed.into_iter().partition(|(w, _)| *w == of(10));
        assert!(
            matches!(failed[..], [(_, Err(Error::Postgres { .. }))]),
            "{failed:?}"
        );
        Vec::from_iter(freed.into_iter().map(|(writer, n)| (writer, n.unwrap())))
    };
    assert_eq!(closes().await, [(of(8), 1)]);
    let nine = NonZeroU16::new(9).unwrap();
    let on = tokio::time::timeout(Duration::from_millis(500), import(&db, db.store(), nine));
    assert!(on.await.is_err(), "an import went on beside its own insert");
    drop(release);
    last.await.unwrap();
    while running(&db, &id).await > 0 {}
    while closes().await != [(of(9), 1)] {}
    holder.batch_execute(&lock("unlock")).await.unwrap();
    assert_eq!(closes().await, [(of(7), 2)]);
    assert_eq!(open_rows(&db).await, [(15, "import:10".to_owned())]);
}
