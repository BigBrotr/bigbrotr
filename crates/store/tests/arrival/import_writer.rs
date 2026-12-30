use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip19::Input;
use bigbrotr_core::{Access, Event, EventId, Kind, Level, Method, PubKey, RelayId};
use bigbrotr_replay::fixtures::{keys, signed, synthetic};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::Key;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self};
use bigbrotr_store::ops::doctor::{Day, closed_days};
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer};
use bigbrotr_store::ops::{Hooks, LOCATORS, rebuild};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::writer::{Block, Checkpoint, Epoch, ImportSighting, ImportWriter, Lane};
use bigbrotr_store::{Error, Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use crate::chain_common::*;
use crate::epoch::{open_rows, session};

const RUN: NonZeroU16 = NonZeroU16::new(7).unwrap();

/// The SQL of the key of the job lock of `run`, as docs/spec/data.md#import names it.
fn job_key(run: u16) -> String {
    format!("hashtext('import:{run}')::bigint")
}

/// The writer of `RUN`, taken from the sequence `import_id`, whose blocks are sealed at `SEAL_MS`.
async fn import(db: &TempDb, store: &Store) -> ImportWriter {
    import_from(db, store, &Checkpoint::new()).await
}

/// `import` of a run that starts at `first`.
async fn import_from(db: &TempDb, store: &Store, first: &Checkpoint) -> ImportWriter {
    import_of(db, store, RUN, first).await
}

/// The writer of `run`, with its `imports` row.
async fn import_of(
    db: &TempDb,
    store: &Store,
    run: NonZeroU16,
    first: &Checkpoint,
) -> ImportWriter {
    let given = format!("SELECT setval('import_id', {run})");
    db.postgres().batch_execute(&given).await.unwrap();
    let row = format!("INSERT INTO imports (id, meta_kinds) VALUES ({run}, [])");
    db.clickhouse().query(&row).execute().await.unwrap();
    let writer = store.import(run, first).await.unwrap();
    writer.with_clock(Arc::new(Manual::new(SEAL_MS)))
}

/// An epoch of collect sealed at `sealed` under a number that it takes, with a copy of each event at its level.
async fn collected(db: &TempDb, copies: &[(&Event, Level)], relay: RelayId, sealed: i64) -> Epoch {
    let number = open_epoch::take(&session(db).await, BodyWriter::Collect(Lane::Live), sealed)
        .await
        .unwrap();
    let mut epoch = testkit::epoch(number);
    for &(e, level) in copies {
        epoch.push(known_copy_at(e, relay, 1, level), Seen::New);
    }
    testkit::seal(&mut epoch, sealed, sealed);
    epoch
}

fn lower_hex(e: &Event) -> String {
    hex::encode(e.id.0)
}

fn sighting(e: &Event, relay: RelayId, method: Method, access: Access, ms: i64) -> ImportSighting {
    ImportSighting {
        id: e.id,
        created_at: e.created_at,
        kind: e.kind,
        relay,
        method,
        access,
        first_seen_ms: ms,
    }
}

/// A block with the full body of each event, seen on `relay` at 1 s.
fn block(events: &[Event], relay: RelayId) -> Block {
    let mut block = Block::default();
    for e in events {
        block.push_body(&known_copy(e, relay, 1));
        block.push_sighting(sighting(e, relay, Method::Req, Access::Anon, 1_000));
    }
    block
}

/// Whether another session can take the job lock of `RUN` now.
async fn lock_is_free(pg: &Client) -> bool {
    key_is_free(pg, &job_key(RUN.get())).await
}

/// Whether another session can take the advisory lock `key` now.
async fn key_is_free(pg: &Client, key: &str) -> bool {
    pg.query_one(
        &format!(
            "SELECT CASE WHEN pg_try_advisory_lock({key}) THEN pg_advisory_unlock({key}) ELSE false END"
        ),
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

fn progress(keys: Value) -> Checkpoint {
    match keys {
        Value::Object(keys) => keys,
        other => panic!("{other} is no object"),
    }
}

/// `(epoch, id prefix)` of `by_arrival`, in the order of the walk.
async fn arrivals(db: &TempDb) -> Vec<(u64, String)> {
    db.clickhouse()
        .query("SELECT epoch, lower(hex(id8)) FROM by_arrival ORDER BY epoch, id8")
        .fetch_all()
        .await
        .unwrap()
}

/// The rows that `arrivals` must give for `events` under `epoch`.
fn arrived(epoch: u64, events: &[Event]) -> Vec<(u64, String)> {
    let mut rows: Vec<(u64, String)> = events
        .iter()
        .map(|e| (epoch, lower_hex(e)[..16].to_owned()))
        .collect();
    rows.sort();
    rows
}

/// The numbers of `batch` of `writer`, rising.
async fn numbers(db: &TempDb, writer: &str) -> Vec<u64> {
    db.postgres()
        .query(
            "SELECT epoch FROM batch WHERE writer = $1 ORDER BY epoch",
            &[&writer],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| u64::try_from(r.get::<_, i64>(0)).unwrap())
        .collect()
}

/// `(state, ended, checkpoint)` of the job row of `RUN`.
async fn job(db: &TempDb) -> (String, bool, Option<String>) {
    let row = db
        .postgres()
        .query_one(
            "SELECT state, ended IS NOT NULL, checkpoint::text FROM job WHERE name = 'import:7'",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

/// An insert with an import id of `run` that runs, as the server goes on with the last insert of a killed import. It
/// ends when the test drops the sender of its `hold_inserts` on `hosts`.
async fn last_insert(db: &TempDb, run: u16) -> tokio::task::JoinHandle<()> {
    let id = format!("import:{}:{run}:0:{}", db.name(), token(db).await);
    let insert = db
        .clickhouse()
        .query("INSERT INTO hosts (id) SELECT 1")
        .with_setting("query_id", id.as_str());
    let task = tokio::spawn(async move { insert.execute().await.unwrap() });
    until_running(db, &id, &task).await;
    task
}

// Property: two blocks of a run write the `events` and `sightings` rows of the input, each sighting with `src` = the
// run, its method (`*_auth` for a session after AUTH) and its first time, the lowest and the highest time included; a
// second copy in one block adds nothing, and a body stated as `lean` or `meta` has the level, the tags and the content
// length of the source. A block with no row is an epoch too. Each block has a `batch` row of `import:7` with the insert
// day of its seal, the job row holds the checkpoint of the last block and is `done` after `finish`, when the job lock is
// free.
// A run that another process writes is refused. A run that is done can be written again: its rows are there, so the
// record stays as it was. The first checkpoint of its caller is in the job row as soon as it is `running`, for a new run
// and for one that was done; one that stopped keeps its own. Source of truth: the input built here, read back with the
// SQL of this test.
#[tokio::test]
async fn rows_and_batches() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 2).await;
    let mut events = synthetic(6);
    // The event that the source holds at `meta` is addressable, so two of its tags are there.
    let tags = [["e", "x"], ["d", "k"], ["expiration", "1796774400"]];
    events[3] = signed(
        &keys()[0],
        events[3].created_at,
        Kind(30_023),
        tags.map(|t| t.map(str::to_owned).to_vec()).to_vec(),
        "text".to_owned(),
    );
    let from = |n: u8| progress(json!({"source": n}));
    let of = |n: u8| Some(format!(r#"{{"source": {n}}}"#));
    drop(import_from(&db, db.store(), &from(1)).await);
    assert_eq!(job(&db).await, ("running".to_owned(), false, of(1)));
    let mut run = import_from(&db, db.store(), &from(2)).await;
    assert_eq!(run.checkpoint(), &from(1));
    assert_eq!(job(&db).await, ("running".to_owned(), false, of(1)));
    let busy = db.store().import(RUN, &from(3)).await;
    assert!(matches!(busy, Err(Error::Import { run: RUN, .. })));

    let seen = [
        (0, 0, Method::Live, Access::Anon, 0, "live"),
        (
            0,
            1,
            Method::Live,
            Access::Auth,
            1_700_000_000_123,
            "live_auth",
        ),
        (1, 0, Method::Req, Access::Anon, 1, "req"),
        (2, 0, Method::Req, Access::Auth, 2, "req_auth"),
        (3, 0, Method::Neg, Access::Anon, 3, "neg"),
        (4, 0, Method::Neg, Access::Auth, 4, "neg_auth"),
        (
            5,
            1,
            Method::Import,
            Access::Anon,
            9_999_999_999_999,
            "import",
        ),
    ];
    let blocks = || -> [Block; 2] {
        let mut blocks = [Block::default(), Block::default()];
        for (i, e) in events.iter().enumerate() {
            let b = &mut blocks[usize::from(i >= 3)];
            match i {
                4 => b.push_stated(&stripped(e, Level::Lean), Poorer::Lean, 77),
                3 => b.push_stated(&stripped(e, Level::Meta), Poorer::Meta, u32::MAX),
                _ => b.push_body(&known_copy(e, relay[0], 1)),
            }
        }
        blocks[0].push_body(&known_copy(&events[0], relay[0], 1));
        for (i, r, method, access, ms, _) in seen {
            blocks[usize::from(i >= 3)]
                .push_sighting(sighting(&events[i], relay[r], method, access, ms));
        }
        blocks
    };
    let [first, second] = blocks();
    let a = run
        .block(first, |_| progress(json!({"row": 3})))
        .await
        .unwrap();
    let b = run
        .block(second, |_| progress(json!({"row": 6})))
        .await
        .unwrap();
    assert_eq!((a.new, a.richer, a.known, a.sightings), (3, 0, 0, 4));
    assert_eq!((b.new, b.richer, b.known, b.sightings), (3, 0, 0, 3));
    let empty = run
        .block(Block::default(), |_| progress(json!({"row": 7})))
        .await
        .unwrap();
    assert_eq!((empty.new, empty.sightings), (0, 0));

    type Row = (String, u64, u16, String, String, u32, String, u16);
    let mut got: Vec<Row> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)), created_at, kind, lower(hex(sig)), content, content_len, toJSONString(tags), ins \
             FROM events",
        )
        .fetch_all()
        .await
        .unwrap();
    got.sort();
    let mut want: Vec<Row> = events
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let received = u32::try_from(e.content.len()).unwrap();
            let (e, len) = match i {
                4 => (stripped(e, Level::Lean), 77),
                3 => (stripped(e, Level::Meta), u32::MAX),
                _ => (e.clone(), received),
            };
            let tags = serde_json::to_string(&e.tags).unwrap();
            let sig = hex::encode(e.sig);
            (
                lower_hex(&e),
                e.created_at,
                e.kind.0,
                sig,
                e.content,
                len,
                tags,
                SEAL_DAY,
            )
        })
        .collect();
    want.sort();
    assert_eq!(got, want);
    let levels: Vec<(String, String)> = db
        .clickhouse()
        .query("SELECT lower(hex(id)), toString(level) FROM events WHERE level != 'full' ORDER BY level DESC")
        .fetch_all()
        .await
        .unwrap();
    let stated = [(3, "meta"), (4, "lean")].map(|(i, l)| (lower_hex(&events[i]), l.to_owned()));
    assert_eq!(
        levels.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(stated)
    );

    let sightings = async || -> Vec<(String, u32, String, u16, i64, u16)> {
        let mut rows = db
            .clickhouse()
            .query(
                "SELECT lower(hex(id)), relay, toString(method), src, toUnixTimestamp64Milli(first_seen), ins \
                 FROM sightings FINAL",
            )
            .fetch_all()
            .await
            .unwrap();
        rows.sort();
        rows
    };
    let mut want: Vec<(String, u32, String, u16, i64, u16)> = seen
        .iter()
        .map(|&(i, r, .., ms, method)| {
            (
                lower_hex(&events[i]),
                relay[r].0,
                method.to_owned(),
                7,
                ms,
                SEAL_DAY,
            )
        })
        .collect();
    want.sort();
    assert_eq!(sightings().await, want);

    let batch: Vec<(i64, i32, i64, i64)> = db
        .postgres()
        .query(
            "SELECT epoch, ins, rows, (extract(epoch FROM w) * 1000)::bigint FROM batch \
             WHERE writer = 'import:7' ORDER BY epoch",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let day = i32::from(SEAL_DAY);
    assert_eq!(
        batch,
        [
            (SEAL_MS, day, 7, SEAL_MS),
            (SEAL_MS + 1, day, 6, SEAL_MS),
            (SEAL_MS + 2, day, 0, SEAL_MS)
        ]
    );
    assert_eq!(
        job(&db).await,
        (
            "running".to_owned(),
            false,
            Some(r#"{"row": 7, "source": 1}"#.to_owned())
        )
    );
    run.finish().await.unwrap();
    assert_eq!(
        job(&db).await,
        (
            "done".to_owned(),
            true,
            Some(r#"{"row": 7, "source": 1}"#.to_owned())
        )
    );
    assert!(lock_is_free(&session(&db).await).await);
    let mut again = import_from(&db, db.store(), &from(4)).await;
    assert_eq!(again.checkpoint(), &from(4));
    assert_eq!(job(&db).await, ("running".to_owned(), false, of(4)));
    for b in blocks() {
        let ack = again.block(b, |_| progress(json!({}))).await.unwrap();
        assert_eq!((ack.new, ack.richer, ack.known), (0, 0, 3));
    }
    assert_eq!(sightings().await, want);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 6);
    again.finish().await.unwrap();
    assert_eq!(broken(&db).await, []);
}

// Property: a block that a failed call can have taken rows of goes out again in the same run, whole, with the copies of its
// relays and under its number, before it is acknowledged; its bodies count as new. The first of its two calls stands
// before its sightings, so when that one fails they are written once. Source of truth: the raw copies in ClickHouse,
// `batch` by SQL, and the calls that this test answers.
#[tokio::test]
async fn a_failed_sync_sends_the_block_again() {
    for failed in [1, 2] {
        let mut db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut call = 0;
        db.sync_with(move || {
            call += 1;
            if call == failed {
                return Err("a test disk that fails".to_owned());
            }
            Ok(())
        });
        let bodies = ["events", "by_arrival"];
        let speak = ["sightings", "id_index", "by_time", "by_author"];
        for table in bodies.iter().chain(&speak).chain(&["relays"]) {
            let stop = format!("SYSTEM STOP MERGES {table}");
            db.clickhouse().query(&stop).execute().await.unwrap();
        }
        let mut run = import(&db, db.store()).await;
        let ack = run.block(block(&synthetic(5), relay), |_| Checkpoint::new());
        let ack = ack.await.unwrap();
        assert_eq!((ack.new, ack.known), (5, 0), "call {failed}");
        let rows = async |table: &str| ch_count(&db, &format!("SELECT count() FROM {table}")).await;
        for table in bodies {
            assert_eq!(rows(table).await, 10, "call {failed}: {table}");
        }
        for table in speak {
            assert_eq!(rows(table).await, 5 * failed, "call {failed}: {table}");
        }
        let copies = format!("SELECT count() FROM relays WHERE id = {}", relay.0);
        assert_eq!(ch_count(&db, &copies).await, 2, "call {failed}");
        let one = "SELECT uniqExact(epoch) FROM by_arrival";
        assert_eq!(ch_count(&db, one).await, 1, "call {failed}");
        let batches = "SELECT count(*) FROM batch";
        let batches = db.postgres().query_one(batches, &[]).await.unwrap();
        assert_eq!(batches.get::<_, i64>(0), 1, "call {failed}");
    }
}

// Property: an import that ends between a failed call and the next good one leaves a block that nobody acknowledged and
// that the disk does not have. Before its number is freed, by its own next start or by `maintain`, its bodies and their
// arrivals are written again and a call covers them: with the parts of before gone, each body is there with its insert
// day and its number, also the one that made a poorer row richer. `maintain` waits for no call: it
// frees the number at the tick after a good one, and after a call that fails it writes them once more, 10 s later at the
// earliest. Source of truth: the rows before, and the parts that this test takes away.
#[tokio::test]
async fn the_blocks_of_a_stopped_import_go_onto_the_disk() {
    for by_maintain in [false, true] {
        let mut db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let (answer, answers) = std::sync::mpsc::channel::<Result<(), String>>();
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let called = Arc::clone(&calls);
        db.sync_with(move || {
            called.fetch_add(1, Ordering::SeqCst);
            answers.recv().unwrap()
        });
        let good = || answer.send(Ok(())).unwrap();
        let bad = || {
            answer
                .send(Err("a test disk that fails".to_owned()))
                .unwrap()
        };
        for table in ["events", "by_arrival"] {
            let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
            db.clickhouse().query(&stop).execute().await.unwrap();
        }
        let events = synthetic(6);
        let mut run = import(&db, db.store()).await;
        let mut poorer = Block::default();
        poorer.push_stated(&stripped(&events[0], Level::Lean), Poorer::Lean, 6);
        good();
        good();
        run.block(poorer, |_| Checkpoint::new()).await.unwrap();
        let day = "SELECT toUInt64(min(ins)) FROM events";
        let first_day = ch_count(&db, day).await;
        let mut run = run.with_clock(Arc::new(Manual::new(SEAL_MS + 86_400_000)));
        let acknowledged = parts_of(&db).await;

        // The block ends in the wait after its second call failed, or in the call after it.
        good();
        bad();
        let ended = tokio::time::timeout(
            Duration::from_secs(1),
            run.block(block(&events, relay), |_| Checkpoint::new()),
        );
        assert!(ended.await.is_err());
        bad();
        drop(run);
        let mut lost = parts_of(&db).await;
        lost.retain(|p| !acknowledged.contains(p));
        let rows = async || -> (Vec<String>, Vec<String>) {
            let read = async |sql: &str| db.clickhouse().query(sql).fetch_all().await.unwrap();
            (
                read("SELECT concat(hex(id), ' ', toString(level), ' ', toString(ins)) FROM events FINAL ORDER BY 1").await,
                read("SELECT concat(hex(id8), ' ', toString(epoch)) FROM by_arrival FINAL ORDER BY 1").await,
            )
        };
        let before = rows().await;
        assert_eq!((before.0.len(), before.1.len()), (6, 7));

        if by_maintain {
            let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
            let tick = async |after_s: u64| {
                let now = now + Duration::from_secs(after_s);
                let writers = db.store().free_stopped_writers(now).await.unwrap();
                writers.into_iter().map(|(_, n)| n.unwrap()).sum::<u64>()
            };
            let sync = async || db.store().disk().sync(db.store().disk().since()).await;
            let copies = "SELECT count() FROM events";
            assert_eq!(tick(0).await, 0);
            let once = ch_count(&db, copies).await;
            assert_eq!((tick(20).await, ch_count(&db, copies).await), (0, once));
            bad();
            assert!(sync().await.is_err());
            assert_eq!((tick(9).await, ch_count(&db, copies).await), (0, once));
            assert_eq!(tick(10).await, 0);
            assert!(ch_count(&db, copies).await > once);
            good();
            sync().await.unwrap();
            assert_eq!(tick(11).await, 1);
        } else {
            good();
            import(&db, db.store()).await;
        }
        assert_eq!(open_rows(&db).await, []);
        for (table, part) in lost {
            let sql = format!("ALTER TABLE {table} DROP PART '{part}'");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        assert_eq!(rows().await, before, "{by_maintain}");
        assert_eq!(ch_count(&db, day).await, first_day);
    }
}

async fn parts_of(db: &TempDb) -> Vec<(String, String)> {
    db.clickhouse()
        .query(
            "SELECT table, name FROM system.parts WHERE database = currentDatabase() AND active \
             AND table IN ('events', 'by_arrival') ORDER BY table, name",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: the checkpoint of a block is made from what the block wrote, and holds it when the block is acknowledged; the
// keys of `note` stay beside it. Bodies of new ids are counted by level, and one that replaces a poorer row is richer.
// Each richer row of a kind whose table was rebuilt after a level raise adds 1 to `late` of that mark, in the
// transaction of the block; a mark that still waits, or is rebuilt now, gets none, and a block with none richer adds
// none. Source of truth: the rows that this test puts in first, and docs/spec/statistics.md#level-raise.
#[tokio::test]
async fn checkpoint_counts_what_was_written() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let of = |n: usize, kind| {
        let text = format!("text {n}");
        signed(&keys()[0], 1_790_000_000, Kind(kind), Vec::new(), text)
    };
    let held = [of(0, 1), of(1, 1), of(2, 5), of(3, 7), of(4, 1)];
    let new = [of(5, 1), of(6, 1), of(7, 1), of(8, 1)];
    let mut run = import(&db, db.store()).await;
    run.note(&progress(json!({"source": "x", "read": 0})))
        .await
        .unwrap();
    let mut poorer = Block::default();
    for e in &held[..4] {
        poorer.push_stated(&stripped(e, Level::Lean), Poorer::Lean, 6);
        poorer.push_sighting(sighting(e, relay, Method::Req, Access::Anon, 1_000));
    }
    run.block(poorer, |_| progress(json!({}))).await.unwrap();
    run.block(block(&held[4..], relay), |_| progress(json!({})))
        .await
        .unwrap();
    db.postgres()
        .batch_execute(
            "INSERT INTO level_raise (tbl, kind, raised, state, late) VALUES \
             ('facet_month', 1, now(), 'done', 0), ('deletion', 1, now(), 'done', 3), \
             ('deletion', 5, now(), 'waiting', 0), ('deletion', 7, now(), 'rebuilding', 0), \
             ('deletion', 6, now(), 'done', 0)",
        )
        .await
        .unwrap();
    let marks = async || -> Vec<(String, i64)> {
        let sql = "SELECT tbl || ' ' || kind, late FROM level_raise ORDER BY tbl, kind";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let late = [
        ("deletion 1", 5),
        ("deletion 5", 0),
        ("deletion 6", 0),
        ("deletion 7", 0),
        ("facet_month 1", 2),
    ]
    .map(|(mark, late)| (mark.to_owned(), late));
    for (n, want) in [[4, 1, 2, 4, 1], [0, 0, 0, 0, 9]].into_iter().enumerate() {
        let mut all = block(&held, relay);
        for (e, level) in new.iter().zip([
            None,
            Some(Poorer::Lean),
            Some(Poorer::Meta),
            Some(Poorer::Meta),
        ]) {
            match level {
                None => all.push_body(&known_copy(e, relay, 1)),
                Some(Poorer::Lean) => all.push_stated(&stripped(e, Level::Lean), Poorer::Lean, 6),
                Some(Poorer::Meta) => all.push_stated(&stripped(e, Level::Meta), Poorer::Meta, 6),
            }
        }
        let ack = run
            .block(all, |a| {
                progress(json!({
                    "block": n,
                    "read": [a.new, a.new_lean, a.new_meta, a.richer, a.known],
                }))
            })
            .await
            .unwrap();
        assert_eq!(
            [ack.new, ack.new_lean, ack.new_meta, ack.richer, ack.known],
            want
        );
        let (_, _, checkpoint) = job(&db).await;
        let checkpoint: Value = serde_json::from_str(&checkpoint.unwrap()).unwrap();
        assert_eq!(checkpoint, json!({"source": "x", "block": n, "read": want}));
        assert_eq!(marks().await, late);
    }
}

/// `e` as a source at `level` holds it (docs/spec/data.md#levels).
fn stripped(e: &Event, level: Level) -> Event {
    let mut e = e.clone();
    e.content = String::new();
    e.tags = level.tags(e.kind, &e.tags);
    if level == Level::Meta {
        e.sig = [0; 64];
    }
    e
}

// Property: each insert of a run has an import id of its own, `import:<database>:7:<n>:<token>` with `n` from 0, and none
// is refused with code 216; the checkpoint has the keys of each block. `import_stopped` is false while a process
// holds the job lock, false while an insert with an id of the run runs with that lock free, and true after; an insert of
// another run does not count. A run that goes on waits for such an insert before it gives a writer. Source of truth:
// `system.query_log` and the ids sent by this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(40);
    let mut run = import(&db, db.store()).await;
    assert!(!db.store().import_stopped(RUN).await.unwrap());
    let (one, two) = (progress(json!({"a": 1})), progress(json!({"b": 2})));
    let a = run.block(block(&events[..20], relay), |_| one).await;
    let b = run.block(block(&events[20..], relay), |_| two).await;
    assert_ne!(a.unwrap().epoch, b.unwrap().epoch);
    assert!(!db.store().import_stopped(RUN).await.unwrap());
    // The copies of the host and the relay once, then for each block the arrivals, one month of bodies, the sightings and
    // the four other locators.
    let sent: Vec<(String, String)> = db
        .query_log(
            &format!(
                "SELECT query_id, type::String FROM system.query_log WHERE current_database = ? \
                 AND query_kind = 'Insert' AND type != 'QueryStart' AND startsWith(query_id, 'import:{}:7:') ORDER BY query_id",
                db.name()
            ),
            16,
        )
        .await;
    assert_eq!(sent.len(), 2 + 2 * 7);
    let token = token(&db).await;
    let want: BTreeSet<(String, String)> = (0..sent.len())
        .map(|n| {
            (
                format!("import:{}:7:{n}:{token}", db.name()),
                "QueryFinish".to_owned(),
            )
        })
        .collect();
    assert!(
        sent.into_iter().collect::<BTreeSet<_>>() == want,
        "an insert has another id"
    );

    drop(run);
    let pg = session(&db).await;
    while !lock_is_free(&pg).await {}
    let release = hold_inserts(&db, "hosts", "1").await;
    let other = last_insert(&db, 77).await;
    assert!(db.store().import_stopped(RUN).await.unwrap());
    let last = last_insert(&db, 7).await;
    assert!(!db.store().import_stopped(RUN).await.unwrap());
    // The inserts stay held until the run has read twice which inserts run: a run that reads them again waits for them.
    let reads = "SELECT query_id FROM system.query_log WHERE current_database = ? AND type = 'QueryStart' \
                 AND startsWith(query, 'SELECT count() FROM system.processes WHERE startsWith(query_id, ')";
    let before = db.query_log::<String>(reads, 0).await.len();
    let mut next = pin!(import(&db, db.store()));
    let waits =
        async { while db.query_log::<String>(reads, before + 2).await.len() < before + 2 {} };
    tokio::select! {
        _ = &mut next => panic!("the run went on beside its insert"),
        () = waits => {}
    }
    assert!(!lock_is_free(&pg).await);
    drop(release);
    let next = next.await;
    assert_eq!(next.checkpoint(), &progress(json!({"a": 1, "b": 2})));
    let id = format!("import:{}:7:0:{token}", db.name());
    assert_eq!(
        running(&db, &id).await,
        0,
        "the run went on beside its insert"
    );
    last.await.unwrap();
    other.await.unwrap();
    next.finish().await.unwrap();
    assert!(db.store().import_stopped(RUN).await.unwrap());
}

// Property: a block that starts while a session holds `prune_pause` writes nothing and frees the job lock, so the import
// counts as stopped; after the unlock it takes the lock again and is acknowledged. Source of truth: the lock held here,
// `batch` and `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pauses_for_a_prune() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(4);
    let mut run = import(&db, db.store()).await;
    run.block(block(&events[..2], relay), |_| progress(json!({"a": 1})))
        .await
        .unwrap();
    let (prune, pg) = (session(&db).await, session(&db).await);
    let key = "hashtext('prune_pause')::bigint";
    prune
        .batch_execute(&format!("SELECT pg_advisory_lock({key})"))
        .await
        .unwrap();
    assert!(!lock_is_free(&pg).await);
    let second = block(&events[2..], relay);
    let waiting = tokio::spawn(async move {
        let ack = run.block(second, |_| progress(json!({"a": 2}))).await;
        ack.map(|_| run)
    });
    while !lock_is_free(&pg).await {
        assert!(!waiting.is_finished(), "the block did not wait");
    }
    assert!(db.store().import_stopped(RUN).await.unwrap());
    assert_eq!(numbers(&db, "import:7").await.len(), 1);
    assert_eq!(open_rows(&db).await, []);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 2);
    prune
        .batch_execute(&format!("SELECT pg_advisory_unlock({key})"))
        .await
        .unwrap();
    let _run = waiting.await.unwrap().unwrap();
    assert!(!lock_is_free(&pg).await);
    assert_eq!(numbers(&db, "import:7").await.len(), 2);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 4);
}

// Property: a block whose call is dropped while it waits for a prune, with the job lock free, ends the run: a later
// block writes nothing, and the lock stays free for the process that goes on, which writes the block. Source of truth:
// the lock held here, `batch` and `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_in_a_pause_ends_the_run() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(2);
    let mut run = import(&db, db.store()).await;
    let (prune, pg) = (session(&db).await, session(&db).await);
    let key = "hashtext('prune_pause')::bigint";
    prune
        .batch_execute(&format!("SELECT pg_advisory_lock({key})"))
        .await
        .unwrap();
    let done = progress(json!({"a": 1}));
    // The session of the run has its answer to the read of `prune_pause`: after the unlock, the block then waits for
    // its next read. Twice, so that the block has that answer too.
    let polls = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state = 'idle' \
                 AND query LIKE 'SELECT EXISTS%prune_pause%'";
    let waits = async {
        while !lock_is_free(&pg).await {}
        while pg_count(&db, polls).await + pg_count(&db, polls).await < 2 {}
    };
    tokio::select! {
        waited = run.block(block(&events[..1], relay), |_| done.clone()) => panic!("the block did not wait: {waited:?}"),
        () = waits => {}
    }
    prune
        .batch_execute(&format!("SELECT pg_advisory_unlock({key})"))
        .await
        .unwrap();
    let later = run
        .block(block(&events[1..], relay), |_| done.clone())
        .await;
    assert!(
        matches!(later, Err(Error::Import { run: RUN, .. })),
        "{later:?}"
    );
    assert!(lock_is_free(&pg).await);
    assert_eq!(numbers(&db, "import:7").await, Vec::<u64>::new());
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
    let mut next = import(&db, db.store()).await;
    next.block(block(&events[1..], relay), |_| done.clone())
        .await
        .unwrap();
    assert_eq!(numbers(&db, "import:7").await.len(), 1);
}

// Property: block A of a run is sealed on day D and still writes when block B of another one, sealed on D + 1, is acknowledged: D stays
// open until A is acknowledged, then it closes with the sightings of A in it. Also when the clock of collect was ahead,
// so that the number of A is a millisecond of D + 1. Source of truth: the insert days of the clock set here, a lock of
// this test that holds the bodies of A, and the rows of each day by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_block_keeps_its_day_open() {
    let day = Day::from(SEAL_DAY);
    let next_day = SEAL_MS + 5_100;
    for ahead in [None, Some(SEAL_MS + 1_000)] {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = synthetic(2);
        let pg = db.postgres();
        pg.batch_execute("UPDATE collect_stop SET clean = true")
            .await
            .unwrap();
        if let Some(epoch) = ahead {
            pg.execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ($1, 'live', now(), $2, 0, 1)",
                &[&epoch, &day],
            )
            .await
            .unwrap();
        }
        let mut run = import(&db, db.store()).await;
        let other = NonZeroU16::new(8).unwrap();
        let other = import_of(&db, db.store(), other, &Checkpoint::new()).await;
        let mut other = other.with_clock(Arc::new(Manual::new(next_day)));
        let held = format!("id = unhex('{}')", lower_hex(&events[0]));
        let release = hold_inserts(&db, "events", &held).await;
        let first = block(&events[..1], relay);
        let a = tokio::spawn(async move { run.block(first, |_| progress(json!({"a": 1}))).await });
        let open = loop {
            assert!(!a.is_finished(), "block A was not held");
            if let [(number, _)] = open_rows(&db).await[..] {
                break number;
            }
        };
        assert_eq!(open, ahead.map_or(SEAL_MS, |n| n + 1));
        let b = other
            .block(block(&events[1..], relay), |_| progress(json!({"b": 1})))
            .await
            .unwrap();
        assert_eq!(b.epoch, u64::try_from(next_day).unwrap());

        let sightings = format!("SELECT count() FROM sightings WHERE ins = {day}");
        let closed = async || closed_days(db.store(), day + 1).await.unwrap();
        assert!(!a.is_finished(), "block A was not held");
        assert_eq!(ch_count(&db, &sightings).await, 0);
        assert_eq!(closed().await, Vec::<Day>::new(), "number {open}");
        drop(release);
        a.await.unwrap().unwrap();
        assert_eq!(ch_count(&db, &sightings).await, 1);
        assert_eq!(closed().await, vec![day]);
    }
}

// Property: a block beside two epochs of collect is an epoch like them. `by_arrival` has one row per body row, under the
// number of the `batch` row of its writer: for a new event and for a full body of an event that is stored `lean`, none
// for an event that the record holds. The richer body keeps the stored insert day and counts as a repeat. Every body is
// in the four other locators, and no number is open at the end. The same block again is an epoch with its sightings and
// no arrival. Source of truth: the events given to each epoch here, and `events`, the locators, `batch` and `repeats` by
// SQL.
#[tokio::test]
async fn block_is_an_epoch() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(8);
    let (first, second) = (&events[..4], &events[4..6]);
    let (lean, known, new) = (&events[..2], &events[2..4], &events[6..]);
    let mut collect = db.writer().await;
    let mut run = import(&db, db.store()).await;
    let mut epochs = Vec::new();
    let copies: Vec<(&Event, Level)> = first
        .iter()
        .zip([Level::Lean, Level::Lean, Level::Full, Level::Full])
        .collect();
    let epoch = collected(&db, &copies, relay, SEAL_MS - 86_400_000).await;
    epochs.push((collect.commit(&epoch).await.unwrap().epoch, first.to_vec()));
    let taken = [lean, known, new].concat();
    let ack = run
        .block(block(&taken, relay), |_| progress(json!({"a": 1})))
        .await
        .unwrap();
    assert_eq!((ack.new, ack.richer, ack.known), (2, 2, 2));
    epochs.push((ack.epoch, [lean, new].concat()));
    let copies: Vec<(&Event, Level)> = second.iter().map(|e| (e, Level::Full)).collect();
    let epoch = collected(&db, &copies, relay, SEAL_MS + 5_000).await;
    epochs.push((collect.commit(&epoch).await.unwrap().epoch, second.to_vec()));
    let want: Vec<(u64, String)> = epochs.iter().flat_map(|(n, e)| arrived(*n, e)).collect();
    assert!(epochs.is_sorted_by(|a, b| a.0 < b.0));
    assert_eq!(arrivals(&db).await, want);
    assert_eq!(numbers(&db, "live").await, [epochs[0].0, epochs[2].0]);
    assert_eq!(numbers(&db, "import:7").await, [epochs[1].0]);
    assert_eq!(open_rows(&db).await, []);

    let days: BTreeMap<String, u16> = db
        .clickhouse()
        .query("SELECT lower(hex(id)), ins FROM events FINAL WHERE level = 'full'")
        .fetch_all::<(String, u16)>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(days.len(), events.len());
    for e in first {
        assert_eq!(days[&lower_hex(e)], SEAL_DAY - 1);
    }
    for e in new {
        assert_eq!(days[&lower_hex(e)], SEAL_DAY);
    }
    let repeats = "SELECT sum(rows)::bigint FROM repeats WHERE tbl = 'events'";
    assert_eq!(pg_count(&db, repeats).await, 2);
    let tagged = "arrayExists(t -> length(t) > 1 AND match(t[1], '^[a-zA-Z]$'), tags)";
    let bodies = format!("SELECT count() FROM events WHERE {tagged}");
    assert!(ch_count(&db, &bodies).await > 0);
    for (table, id, bodies) in [
        ("id_index", "id8", "1"),
        ("by_time", "id8", "1"),
        ("by_author", "id8", "1"),
        ("tags", "id4", tagged),
    ] {
        let missing = format!(
            "SELECT count() FROM events WHERE {bodies} \
             AND substring(id, 1, {}) NOT IN (SELECT {id} FROM {table})",
            &id[2..]
        );
        assert_eq!(ch_count(&db, &missing).await, 0, "{table}");
    }

    let again = run
        .block(block(&taken, relay), |_| progress(json!({"a": 2})))
        .await
        .unwrap();
    assert_eq!((again.new, again.richer, again.known), (0, 0, 6));
    assert_eq!(arrivals(&db).await, want);
    assert_eq!(numbers(&db, "import:7").await, [epochs[1].0, again.epoch]);
    assert_eq!(open_rows(&db).await, []);
    assert_eq!(broken(&db).await, []);
}

// Property: collect takes a number above the open one of a block and is acknowledged first: until the block ends, the
// walk by arrival ends below the number of the block and gives no row of either; once the block is acknowledged the walk
// gives both, in the order of the numbers. Source of truth: a lock of this test on the job row, which holds the
// acknowledgement of the block and nothing of collect, and `by_arrival` up to the end by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lower_number_ends_last() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(5);
    let mut collect = db.writer().await;
    let mut commit = async |events: &[Event], sealed: i64| {
        let copies: Vec<(&Event, Level)> = events.iter().map(|e| (e, Level::Full)).collect();
        let epoch = collected(&db, &copies, relay, sealed).await;
        collect.commit(&epoch).await.unwrap().epoch
    };
    let walk = async || -> Vec<(u64, String)> {
        let end = open_epoch::end_of_walk(db.postgres())
            .await
            .unwrap()
            .unwrap();
        let mut rows = arrivals(&db).await;
        rows.retain(|(epoch, _)| *epoch <= end);
        rows
    };
    let before = commit(&events[..1], SEAL_MS - 1_000).await;
    let mut run = import(&db, db.store()).await;
    let holder = session(&db).await;
    holder
        .batch_execute("BEGIN; SELECT 1 FROM job FOR UPDATE")
        .await
        .unwrap();
    let block = block(&events[1..3], relay);
    let block = tokio::spawn(async move { run.block(block, |_| progress(json!({"a": 1}))).await });
    while !arrivals(&db).await.iter().any(|(n, _)| *n > before) {
        assert!(!block.is_finished());
    }
    let after = commit(&events[3..], SEAL_MS + 1_000).await;
    let [(open, writer)] = &open_rows(&db).await[..] else {
        panic!("one number is open");
    };
    assert_eq!(writer, "import:7");
    let open = u64::try_from(*open).unwrap();
    assert!(before < open && open < after);
    assert_eq!(walk().await, arrived(before, &events[..1]));
    holder.batch_execute("COMMIT").await.unwrap();
    assert_eq!(block.await.unwrap().unwrap().epoch, open);
    let all = [
        arrived(before, &events[..1]),
        arrived(open, &events[1..3]),
        arrived(after, &events[3..]),
    ];
    assert_eq!(walk().await, all.concat());
}

// Property: a block that ClickHouse refuses after it took its number ends the run: no `batch` row, the number stays open
// and holds the walk, and a later call sends nothing. The run that goes on has the checkpoint of the last acknowledged
// block; it has deleted the open row before it gives a writer, and its next block has a new number, above the freed one.
// A relay that the registry does not hold ends the run before a number is taken. Source of truth: the right on `events`
// that the test revokes, `open_epoch` and `batch` by SQL.
#[tokio::test]
async fn run_that_goes_on_frees_first() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(4);
    let role = db.store_as("collect").await;
    let with_role = async || import(&db, &role).await;
    let mut run = with_role().await;
    let first = run
        .block(block(&events[..1], relay), |_| progress(json!({"file": 1})))
        .await
        .unwrap();
    refuse(&db, "events").await;
    let failed = run
        .block(block(&events[1..], relay), |_| progress(json!({"file": 2})))
        .await;
    assert!(matches!(failed, Err(Error::ClickHouse { .. })));
    allow(&db, "events").await;
    let later = run
        .block(block(&events[1..], relay), |_| progress(json!({"file": 2})))
        .await;
    assert!(matches!(later, Err(Error::Import { run: RUN, .. })));
    assert!(matches!(run.finish().await, Err(Error::Import { .. })));
    let cut = i64::try_from(first.epoch).unwrap() + 1;
    assert_eq!(open_rows(&db).await, [(cut, "import:7".to_owned())]);
    let end = async || open_epoch::end_of_walk(db.postgres()).await.unwrap();
    assert_eq!(end().await, Some(first.epoch));
    assert_eq!(arrivals(&db).await.len(), 4);

    let run = with_role().await;
    assert_eq!(run.checkpoint(), &progress(json!({"file": 1})));
    assert_eq!(open_rows(&db).await, []);
    let sealed = Arc::new(Manual::new(SEAL_MS + 60_000));
    let mut run = run.with_clock(sealed);
    let second = run
        .block(block(&events[1..], relay), |_| progress(json!({"file": 2})))
        .await
        .unwrap();
    assert_eq!(
        (second.new, second.epoch),
        (3, u64::try_from(SEAL_MS + 60_000).unwrap())
    );
    assert_eq!(end().await, Some(second.epoch));

    let unknown = run
        .block(block(&events[..1], RelayId(999)), |_| {
            progress(json!({"file": 3}))
        })
        .await;
    assert!(matches!(unknown, Err(Error::NoRelay { relay: 999 })));
    assert_eq!(open_rows(&db).await, []);
    assert!(run.finish().await.is_err());
    let run = with_role().await;
    assert_eq!(run.checkpoint(), &progress(json!({"file": 2})));
    run.finish().await.unwrap();
    assert_eq!(broken(&db).await, []);
}

// Property: `free_stopped_writers` deletes the open rows of a run whose job lock is free and whose inserts have ended,
// also when the run is done, and returns the run with their number. The row stays while a session holds the job lock of
// the run, and while an insert with its id runs. With no open row it does nothing. Source of truth: the rows planted
// here, the lock and the insert of this test, `open_epoch` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_run_frees_its_numbers() {
    let db = TempDb::without_fsync().await;
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    let free = async |now: SystemTime| -> Vec<(BodyWriter, u64)> {
        let writers = db.store().free_stopped_writers(now).await.unwrap();
        writers.into_iter().map(|(w, n)| (w, n.unwrap())).collect()
    };
    assert_eq!(free(now).await, []);
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:7'), (12, 'import:7'), (13, 'import:8'), (14, 'import:9'); \
             INSERT INTO job (name, state) VALUES ('import:7', 'running'), ('import:8', 'done'), ('import:9', 'running')",
        )
        .await
        .unwrap();
    let holder = session(&db).await;
    holder
        .batch_execute(&format!("SELECT pg_advisory_lock({})", job_key(7)))
        .await
        .unwrap();
    let release = hold_inserts(&db, "hosts", "1").await;
    let last = last_insert(&db, 9).await;
    let of = |run| BodyWriter::Import(NonZeroU16::new(run).unwrap());
    assert_eq!(free(now).await, [(of(8), 1)]);
    let held = [(11, "import:7"), (12, "import:7"), (14, "import:9")];
    assert_eq!(open_rows(&db).await, held.map(|(n, w)| (n, w.to_owned())));
    drop(release);
    last.await.unwrap();
    let id = format!("import:{}:9:0:{}", db.name(), token(&db).await);
    while running(&db, &id).await > 0 {}
    assert_eq!(free(now).await, [(of(9), 1)]);
    holder
        .batch_execute(&format!("SELECT pg_advisory_unlock({})", job_key(7)))
        .await
        .unwrap();
    assert_eq!(free(now).await, [(of(7), 2)]);
    assert_eq!(open_rows(&db).await, []);

    db.postgres()
        .batch_execute("INSERT INTO open_epoch VALUES (15, 'import:07')")
        .await
        .unwrap();
    assert!(db.store().free_stopped_writers(now).await.is_err());
    assert_eq!(open_rows(&db).await.len(), 1);
}

// Property: a release that fails for one stopped writer comes back as the error of that writer; the writer before it and
// the one after it are freed and named, and the row of the failed one stays. Source of truth: a trigger of this test
// that refuses the delete for run 4, and `open_epoch` by SQL.
#[tokio::test]
async fn failed_release_hides_no_other() {
    let db = TempDb::without_fsync().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:3'), (12, 'import:4'), (13, 'import:5'), (14, 'import:5'); \
             CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
               $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
             CREATE TRIGGER refuse BEFORE DELETE ON open_epoch FOR EACH ROW WHEN (OLD.writer = 'import:4') \
               EXECUTE FUNCTION refuse()",
        )
        .await
        .unwrap();
    let writers = db.store().free_stopped_writers(UNIX_EPOCH).await.unwrap();
    let of = |run| BodyWriter::Import(NonZeroU16::new(run).unwrap());
    let [
        (first, Ok(1)),
        (failed, Err(Error::Postgres { .. })),
        (last, Ok(2)),
    ] = &writers[..]
    else {
        panic!("{writers:?}");
    };
    assert_eq!([*first, *failed, *last], [of(3), of(4), of(5)]);
    assert_eq!(open_rows(&db).await, [(12, "import:4".to_owned())]);
}

// Property: what the release of a cut block reads of the tags follows what the block held, not what others stored on its
// day: with 20 events of more than 1 MB between the keys of its bodies, the statement that writes its `tags` rows reads less
// than one of them. Source of truth: docs/spec/data.md#import, the events written here, `system.query_log`.
#[tokio::test]
async fn cut_block_reads_the_tags_of_its_own_bodies() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let role = db.store_as("collect").await;
    let events = small_events();
    let mut run = import(&db, &role).await;
    refuse(&db, "tags").await;
    let cut = run
        .block(block(&events, relay), |_| Checkpoint::new())
        .await;
    assert!(matches!(cut, Err(Error::ClickHouse { .. })), "{cut:?}");
    large_neighbours(&db, &events[0]).await;
    import(&db, db.store()).await;
    assert_eq!(ch_count(&db, "SELECT count() FROM tags").await, 4);
    let read = read_for_tags(&db).await;
    assert!(read < 1_000_000, "{read} bytes");
}

// Property (fault injection, #2604): a block whose locator inserts, all or one, are refused ends after its bodies: a new one, and the
// full body of an event stored at `meta` the day before, which keeps that insert day. The release of its number, by the
// run that goes on or by maintain before it, writes the rows of both in each locator first, so each locator has the rows
// of a run whose block was not refused, and a lookup finds the new event. The same block again finds both bodies known.
// Source of truth: that run in a second database.
#[tokio::test]
async fn cut_block_gets_its_locators() {
    let tagged = |n: u64, value: &str| {
        let tags = vec![vec!["t".to_owned(), value.to_owned()]];
        signed(
            &keys()[0],
            1_790_000_000 + n,
            Kind(1),
            tags,
            format!("text {n}"),
        )
    };
    let events = [tagged(0, "stored"), tagged(1, "new")];
    // The record with the first event at `meta` since the day before, and the role that imports.
    let start = async || {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let sealed = SEAL_MS - 86_400_000;
        let epoch = collected(&db, &[(&events[0], Level::Meta)], relay, sealed).await;
        db.writer().await.commit(&epoch).await.unwrap();
        let role = db.store_as("collect").await;
        (db, role, relay)
    };
    let (db, role, relay) = start().await;
    let mut run = import(&db, &role).await;
    let ack = run
        .block(block(&events, relay), |_| Checkpoint::new())
        .await;
    let ack = ack.unwrap();
    assert_eq!((ack.new, ack.richer), (1, 1));
    run.finish().await.unwrap();
    let whole = locators(&db).await;

    let new = Input::Hex(events[1].id);
    let cuts = [&LOCATORS[..], &LOCATORS[..]].into_iter();
    let cuts = cuts.chain(LOCATORS.each_ref().map(std::slice::from_ref));
    for (n, refused) in cuts.enumerate() {
        let tick_before = n % 2 == 1;
        let (db, role, relay) = start().await;
        canon_loader(&db).await;
        let mut run = import(&db, &role).await;
        for locator in refused {
            refuse(&db, locator.as_str()).await;
        }
        let cut = run
            .block(block(&events, relay), |_| Checkpoint::new())
            .await;
        assert!(matches!(cut, Err(Error::ClickHouse { .. })), "{cut:?}");
        assert_eq!(
            ch_count(&db, "SELECT count() FROM events FINAL WHERE level = 'full'").await,
            2
        );
        if tick_before {
            // Nothing is released while the session of the run or an insert of the block is still there. The block ends
            // at its first refusal, so another insert can reach the server later: maintain asks again at each tick.
            let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
            let freed = loop {
                let freed = db.store().free_stopped_writers(now).await.unwrap();
                if !freed.is_empty() {
                    break freed;
                }
            };
            assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
        }
        // Another user goes on: the role never gets its right back, so a late insert of the cut block is refused too.
        let mut run = import(&db, db.store()).await;
        assert_eq!(open_rows(&db).await, []);
        assert_eq!(locators(&db).await, whole);
        let found = lookup::event(db.store(), &new, None, SEAL_MS).await;
        assert!(found.is_ok(), "{:?}", found.err());

        let again = run
            .block(block(&events, relay), |_| Checkpoint::new())
            .await;
        let again = again.unwrap();
        assert_eq!((again.new, again.richer, again.known), (0, 0, 2));
        run.finish().await.unwrap();
        assert_eq!(locators(&db).await, whole);
        assert_eq!(broken(&db).await, []);
    }
}

// Property: `maintain` releases a cut block by the keys of its bodies, in slices: no statement opens more of `events` than
// one month has, a tick that leaves slices releases nothing, and then each body has its rows in each locator and no other
// row is there. Boundaries: more bodies than a tick writes, of one author in one second, and some in months of their own.
// Source of truth: `events`, the granules in `system.query_log` and `system.parts`, the locators by SQL.
#[tokio::test]
async fn a_cut_block_is_released_in_slices_of_its_keys() {
    const SECOND: u64 = 1_790_000_000;
    let db = TempDb::without_fsync().await;
    // The granules of a month then count each copy of a body that a release writes again.
    let stop = "SYSTEM STOP MERGES events";
    db.clickhouse().query(stop).execute().await.unwrap();
    a_year_of_others(&db).await;
    let before = "SELECT count() FROM events WHERE ins = 1";
    assert_eq!(ch_count(&db, before).await, 240_000);
    let at = |n: u64| SECOND - 2_678_400 * n.saturating_sub(50_049);
    let own = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, unhex(repeat('ab', 32)), {SECOND} - 2678400 * greatest(toInt64(number) - 50049, 0), \
           SHA256(toString(number)), toFixedString('', 64), [['t', concat('cut ', toString(number % 7))]], '', 0, 'full', 2 \
         FROM numbers(50056)"
    );
    db.clickhouse().query(&own).execute().await.unwrap();
    let mut keys: Vec<Key> = (0..50_056)
        .map(|n: u64| Key {
            kind: Kind(1),
            pubkey: PubKey([0xab; 32]),
            created_at: at(n),
            id: EventId(Sha256::digest(n.to_string()).into()),
        })
        .collect();
    // By month, as an import writes them.
    keys.sort_unstable_by_key(|key| key.created_at);
    cut_block(&db, &keys).await;

    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    let from = clock_us(&db).await;
    let rows = "SELECT count() FROM by_time FINAL";
    let mut seen = Vec::new();
    let freed = loop {
        let freed = db.store().free_stopped_writers(now).await.unwrap();
        seen.push(ch_count(&db, rows).await);
        if !freed.is_empty() {
            break freed;
        }
        assert_eq!(open_rows(&db).await.len(), 1);
    };
    assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
    assert!(seen.iter().any(|n| (1..50_056).contains(n)), "{seen:?}");
    let (most, month, all) = marks_of_events(&db, from).await;
    assert!(most <= month && month < all / 2, "{most} {month} {all}");

    // The bodies of the others came by SQL and have no locator row.
    for (locator, key, of) in [
        (
            "id_index",
            "id8, created_at, kind, pk4",
            "substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4)",
        ),
        (
            "by_time",
            "kind, created_at, id8, pk4",
            "kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4)",
        ),
        (
            "by_author",
            "pk8, created_at, kind, id8",
            "substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8)",
        ),
        (
            "tags",
            "name, value, created_at, kind, pk4, id4",
            "'t', tags[1][2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4)",
        ),
    ] {
        let all = format!("SELECT count() FROM {locator} FINAL");
        let lacks = format!(
            "SELECT count() FROM events FINAL WHERE ins != 1 AND ({of}) NOT IN (SELECT {key} FROM {locator})"
        );
        assert_eq!(
            (ch_count(&db, &all).await, ch_count(&db, &lacks).await),
            (50_056, 0),
            "{locator}"
        );
    }
}

// Property: whatever the parts of `events` are, the release of a cut block writes the locator rows of each body that the
// block stored and of no other, and frees the number. The parts end anywhere, also with one row or with one author, some
// authors begin alike, many bodies share a second, the block names some that nobody stored, and `by_arrival` holds no row
// of it. Source of truth: the list of this test.
#[tokio::test]
async fn a_cut_block_is_whole_whatever_the_parts() {
    // splitmix64
    let mut state = 3_037_u64;
    let mut next = move |below: usize| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((z ^ (z >> 31)) % u64::try_from(below).unwrap()).unwrap()
    };
    let author = |n: usize| {
        format!(
            "{}{:056x}",
            ["00000000", "abcdef01", "ffffffff"][n % 3],
            n / 3
        )
    };
    let db = TempDb::without_fsync().await;
    let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    run("SYSTEM STOP MERGES events".to_owned()).await;
    let key = |kind: u16, pubkey: &str, created_at: usize, id: &str| Key {
        kind: Kind(kind),
        pubkey: PubKey(hex::decode(pubkey).unwrap().try_into().unwrap()),
        created_at: u64::try_from(created_at).unwrap(),
        id: EventId(hex::decode(id).unwrap().try_into().unwrap()),
    };
    let (mut named, mut wanted) = (Vec::new(), BTreeSet::new());
    for part in 0..90 {
        let rows = [1, 1, 1, 2, 3, 40, 255, 256, 257][next(9)];
        // A part of the bodies of one author, or of any; of one month, as a part of the table is.
        let (only, month) = ((next(3) == 0).then(|| next(15)), next(3));
        let mut bodies = Vec::new();
        for n in 0..rows {
            let of = only.unwrap_or_else(|| next(15));
            let at = 1_785_000_000 + 2_678_400 * month + next(4);
            let id = hex::encode(Sha256::digest(format!("{part} {n}")));
            let (kind, pubkey) = ([1, 7][next(2)], author(of));
            bodies.push(format!(
                "({kind}, unhex('{pubkey}'), {at}, unhex('{id}'), toFixedString('', 64), [['t', 'x']], '', 0, 'full', 1)"
            ));
            // The last author has events of others alone.
            if of < 14 && next(4) > 0 {
                named.push(key(kind, &pubkey, at, &id));
                wanted.insert(id[..16].to_uppercase());
            }
        }
        run(format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
            bodies.join(", ")
        ))
        .await;
    }
    for n in 0..50 {
        let id = hex::encode(Sha256::digest(format!("never stored {n}")));
        named.push(key(1, &author(next(14)), 1_785_000_000 + next(4), &id));
    }
    let stored = "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'events' AND active";
    assert_eq!(ch_count(&db, stored).await, 90);

    cut_block(&db, &named).await;
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    let freed = db.store().free_stopped_writers(now).await.unwrap();
    assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
    for (locator, id, long) in [
        ("by_arrival", "id8", 16),
        ("id_index", "id8", 16),
        ("by_time", "id8", 16),
        ("by_author", "id8", 16),
        ("tags", "id4", 8),
    ] {
        let found: Vec<String> = db
            .clickhouse()
            .query(&format!("SELECT DISTINCT hex({id}) FROM {locator}"))
            .fetch_all()
            .await
            .unwrap();
        let found: BTreeSet<String> = found.into_iter().collect();
        let wanted: BTreeSet<String> = wanted.iter().map(|id| id[..long].to_owned()).collect();
        assert!(
            found == wanted,
            "{locator}: {} of {}",
            found.len(),
            wanted.len()
        );
    }
}

/// The open number of a block of the import that names the bodies of `keys`, whose process ended.
async fn cut_block(db: &TempDb, keys: &[Key]) -> u64 {
    let mut pg = session(db).await;
    open_epoch::take_block(&mut pg, RUN, SEAL_MS, keys)
        .await
        .unwrap()
}

/// What the first release that finds the import stopped gives: the session of a run that was dropped ends a moment later.
async fn released(db: &TempDb) -> Result<u64, Error> {
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    loop {
        if let Some((_, freed)) = db.store().free_stopped_writers(now).await.unwrap().pop() {
            return freed;
        }
        tokio::task::yield_now().await;
    }
}

// Property (fault injection): the number of a cut block stays open while a locator lacks a row of one of its stored
// bodies, also when ClickHouse took the insert: each release says which locator, and the first one that finds the rows
// frees it. Source of truth: a table that keeps no row, `open_epoch` and the locator by SQL.
#[tokio::test]
async fn a_block_whose_locator_lacks_a_row_keeps_its_number() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let role = db.store_as("collect").await;
    let mut run = import(&db, &role).await;
    refuse(&db, "by_time").await;
    let cut = run
        .block(block(&synthetic(4), relay), |_| Checkpoint::new())
        .await;
    assert!(matches!(cut, Err(Error::ClickHouse { .. })), "{cut:?}");
    drop(run);

    swallow(&db, "by_time").await;
    for _ in 0..2 {
        let freed = released(&db).await;
        assert!(
            matches!(
                freed,
                Err(Error::LocatorRows {
                    table: "by_time",
                    lacks: 4
                })
            ),
            "{freed:?}"
        );
        assert_eq!(open_rows(&db).await.len(), 1);
    }
    keep(&db, "by_time").await;
    assert_eq!(released(&db).await.unwrap(), 1);
    assert_eq!(open_rows(&db).await, []);
    assert_eq!(ch_count(&db, "SELECT count() FROM by_time").await, 4);
}

// Property: a block that was cut before its bodies names them and none is stored: `maintain` frees its number all the same, writes no locator row, and the walk goes on. Source of truth: the right on `events` that the test
// revokes, `open_epoch` and the tables by SQL.
#[tokio::test]
async fn a_block_with_no_stored_body_is_released() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(4);
    let role = db.store_as("collect").await;
    let mut run = import(&db, &role).await;
    let first = run
        .block(block(&events[..1], relay), |_| Checkpoint::new())
        .await
        .unwrap();
    refuse(&db, "events").await;
    let cut = run
        .block(block(&events[1..], relay), |_| Checkpoint::new())
        .await;
    assert!(matches!(cut, Err(Error::ClickHouse { .. })), "{cut:?}");
    drop(run);
    assert_eq!(open_rows(&db).await.len(), 1);

    assert_eq!(released(&db).await.unwrap(), 1);
    assert_eq!(open_rows(&db).await, []);
    let named = "SELECT count() FROM by_arrival FINAL";
    assert_eq!(ch_count(&db, named).await, 4);
    for table in ["events", "id_index", "by_time", "by_author"] {
        let rows = format!("SELECT count() FROM {table}");
        assert_eq!(ch_count(&db, &rows).await, 1, "{table}");
    }
    let end = open_epoch::end_of_walk(db.postgres()).await.unwrap();
    assert_eq!(end, Some(first.epoch));
}

// Property: a slice whose tags do not fit the memory of a job is cut, for the bodies that are written again and for the
// rows of `tags`, and gets the same rows. Source of truth: the rows of the release with no such limit, and the codes in
// `system.query_log`.
#[tokio::test]
async fn a_slice_of_tags_that_does_not_fit_is_cut() {
    let db = TempDb::without_fsync().await;
    let run = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    run("INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, unhex(repeat('ab', 32)), 1785000000 + number, SHA256(toString(number)), toFixedString('', 64), \
                arrayMap(i -> ['p', lower(hex(sipHash128(number, i, 2)))], range(100)), '', 0, 'full', 1 \
         FROM numbers(8000)")
    .await;
    let keys: Vec<Key> = (0..8_000_u64)
        .map(|n| Key {
            kind: Kind(1),
            pubkey: PubKey([0xab; 32]),
            created_at: 1_785_000_000 + n,
            id: EventId(Sha256::digest(n.to_string()).into()),
        })
        .collect();
    let release = async |store: &Store| -> (u64, u64) {
        run("TRUNCATE TABLE tags").await;
        cut_block(&db, &keys).await;
        let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
        let freed = store.free_stopped_writers(now).await.unwrap();
        assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
        let rows = "SELECT count(), sum(cityHash64(*)) FROM tags FINAL";
        db.clickhouse().query(rows).fetch_one().await.unwrap()
    };
    let whole = release(db.store()).await;
    assert_eq!(whole.0, 800_000);
    let small = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 100000000";
    let small = db.store_limited(small).await;
    assert_eq!(release(&small).await, whole);
    for table in ["events", "tags"] {
        let refused = format!(
            "SELECT exception_code FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND exception_code IN (241, 734) AND startsWith(query, 'INSERT INTO {table} ')"
        );
        let codes = db.query_log::<i32>(&refused, 1).await;
        assert!(!codes.is_empty(), "{table}");
    }
}

// Property: a cut block whose keys are not whole is not released: each tick says so, and the number stays open, so a lookup
// of a body with no locator row never answers "not found". A block that writes no body has no key, and its number goes.
// Source of truth: the rows of `open_body` that this test takes away, `open_epoch` by SQL.
#[tokio::test]
async fn a_block_whose_keys_are_not_whole_keeps_its_number_open() {
    let key = |n: u64| Key {
        kind: Kind(1),
        pubkey: PubKey([0xab; 32]),
        created_at: 1_785_000_000 + n,
        id: EventId(Sha256::digest(n.to_string()).into()),
    };
    let keys: Vec<Key> = (0..20_001).map(key).collect();
    for lost in [
        "DELETE FROM open_body WHERE part = 0",
        "DELETE FROM open_body WHERE part = 1",
        "DELETE FROM open_body WHERE part = 2",
        "DELETE FROM open_body",
        "UPDATE open_body SET keys = substring(keys from 75) WHERE part = 1",
    ] {
        let db = TempDb::without_fsync().await;
        cut_block(&db, &keys).await;
        db.postgres().batch_execute(lost).await.unwrap();
        for _ in 0..2 {
            let freed = released(&db).await;
            assert!(
                matches!(freed, Err(Error::Import { run: RUN, .. })),
                "{lost}: {freed:?}"
            );
            assert_eq!(open_rows(&db).await.len(), 1);
        }
    }
    let db = TempDb::without_fsync().await;
    cut_block(&db, &[]).await;
    assert_eq!(released(&db).await.unwrap(), 1);
    assert_eq!(open_rows(&db).await, []);
}

// Property: the release of a cut block finds its bodies also when `by_arrival` has lost the rows of its number, and each
// body has its row in every locator afterwards: a rebuild made while the number was open gives the bodies other
// numbers, the window takes the week of the number, and a power cut in the first call of the block can keep the bodies
// and not their `by_arrival` rows. By `maintain` and by the run that goes on. Source of truth: the events of this test,
// the locators by SQL.
#[tokio::test]
async fn a_cut_block_is_whole_after_its_arrivals_are_lost() {
    for lost in ["rebuild", "window", "power cut"] {
        for by_maintain in [true, false] {
            let db = TempDb::without_fsync().await;
            let tagged = |n: u64| {
                let tags = vec![vec!["t".to_owned(), n.to_string()]];
                signed(&keys()[0], 1_790_000_000 + n, Kind(1), tags, n.to_string())
            };
            let events: Vec<Event> = (0..4).map(tagged).collect();
            cut_after_its_bodies(&db, &events).await;
            let number = open_rows(&db).await[0].0;
            match lost {
                "rebuild" => {
                    let room = DiskFreeMin::Bytes(1);
                    rebuild::run(db.store(), Locator::ByArrival, room, &mut |_| {})
                        .await
                        .unwrap();
                }
                "window" => {
                    let later = SEAL_MS + 60 * 86_400_000;
                    let newest = format!(
                        "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) VALUES ({later}, 'abcdefgh', 1, 1, 'abcd')"
                    );
                    db.clickhouse().query(&newest).execute().await.unwrap();
                    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(later).unwrap());
                    let weeks = rebuild::trim_arrivals(db.store(), 35, now).await.unwrap();
                    assert_eq!(weeks, 1);
                }
                _ => {
                    let empty = "TRUNCATE TABLE by_arrival";
                    db.clickhouse().query(empty).execute().await.unwrap();
                }
            }
            let of_number = format!("SELECT count() FROM by_arrival FINAL WHERE epoch = {number}");
            assert_eq!(ch_count(&db, &of_number).await, 0, "{lost}");

            if by_maintain {
                assert_eq!(released(&db).await.unwrap(), 1);
            } else {
                import(&db, db.store()).await;
            }
            assert_eq!(open_rows(&db).await, []);
            assert_eq!(ch_count(&db, &of_number).await, 4, "{lost}");
            for locator in LOCATORS {
                let rows = format!("SELECT count() FROM {} FINAL", locator.as_str());
                let rows = ch_count(&db, &rows).await;
                assert_eq!(rows, 4, "{lost}, {}", locator.as_str());
            }
        }
    }
}

// Property: a disk that refuses each call, and a killed import that nobody runs again: the ticks of `maintain` leave a
// bounded number of copies of its open block, however many they are. Source of truth: `events` by SQL.
#[tokio::test]
async fn a_disk_that_refuses_each_call_bounds_the_copies_of_a_block() {
    let mut db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    db.sync_with(|| Err("a test disk that fails".to_owned()));
    for table in ["events", "by_arrival"] {
        let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let mut run = import(&db, db.store()).await;
    let ended = tokio::time::timeout(
        Duration::from_secs(1),
        run.block(block(&synthetic(6), relay), |_| Checkpoint::new()),
    );
    assert!(ended.await.is_err());
    drop(run);
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    let mut copies = Vec::new();
    for _ in 0..8 {
        db.store().free_stopped_writers(now).await.unwrap();
        let call = db.store().disk().sync(db.store().disk().since()).await;
        assert!(call.is_err());
        copies.push(ch_count(&db, "SELECT count() FROM events").await);
    }
    assert_eq!(copies[3], copies[7], "{copies:?}");
}

/// The record with a block of `events` that was cut after its bodies: no process writes its run, and its number is open.
async fn cut_after_its_bodies(db: &TempDb, events: &[Event]) {
    let relay = relays(db, 1).await[0];
    let mut run = import(db, &db.store_as("collect").await).await;
    refuse(db, "sightings").await;
    // Boxed: it is part of the future of a test.
    let cut = Box::pin(run.block(block(events, relay), |_| Checkpoint::new())).await;
    assert!(matches!(cut, Err(Error::ClickHouse { .. })), "{cut:?}");
    drop(run);
    while !db.store().import_stopped(RUN).await.unwrap() {}
    let bodies = ch_count(db, "SELECT count() FROM events").await;
    assert_eq!(bodies, u64::try_from(events.len()).unwrap());
    assert_eq!(open_rows(db).await.len(), 1);
}

/// The release of the stopped imports, as a tick of maintain makes it.
fn tick_of(db: &Arc<TempDb>) -> tokio::task::JoinHandle<u64> {
    let db = Arc::clone(db);
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    tokio::spawn(async move {
        let freed = db.store().free_stopped_writers(now).await.unwrap();
        freed.into_iter().map(|(_, n)| n.unwrap()).sum()
    })
}

/// A release whose insert into `events` waits on the hold of the test. A late insert of the cut block can still reach the
/// server and end a tick with nothing: the next one goes on.
async fn held_release(db: &Arc<TempDb>) -> tokio::task::JoinHandle<u64> {
    loop {
        let mut tick = tick_of(db);
        tokio::select! {
            _ = waiting(db) => return tick,
            freed = &mut tick => assert_eq!(freed.unwrap(), 0),
        }
    }
}

/// A release in the middle of a prune, for `Hooks::awaiting`: its insert into `events` has read the rows of the cut block
/// at the return, and lands them once the prune waits for it. The insert of a copy that comes later waits for nothing.
struct Beside {
    release: tokio::task::JoinHandle<()>,
    was_awaited: Arc<AtomicBool>,
}

impl Beside {
    /// After the prune: it waited for the release, which is over at the return.
    async fn was_awaited(self) {
        assert!(
            self.was_awaited.load(Ordering::SeqCst),
            "the prune waited for no copy"
        );
        self.release.await.unwrap();
    }
}

async fn release_beside(db: &Arc<TempDb>) -> Beside {
    let hold = hold_landing(db, "events", "kind").await;
    let release = held_release(db).await;
    drop_hold(db).await;
    let was_awaited = Arc::new(AtomicBool::new(false));
    let (db, awaited) = (Arc::clone(db), Arc::clone(&was_awaited));
    let release = tokio::spawn(async move {
        // The last statement of the session of its door: the lock is not free, as the release holds it.
        let waits = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND application_name = 'bigbrotr:lock:copies' AND query LIKE 'SELECT pg_try_advisory_lock(%'";
        while pg_count(&db, waits).await == 0 {}
        awaited.store(true, Ordering::SeqCst);
        drop(hold);
        release.await.unwrap();
    });
    Beside {
        release,
        was_awaited,
    }
}

/// No later insert waits on the hold of the test; one that waits keeps the constraint that it began with.
async fn drop_hold(db: &TempDb) {
    let free = "ALTER TABLE events DROP CONSTRAINT held";
    db.clickhouse().query(free).execute().await.unwrap();
}

/// The error of a prune that gave up its wait for a copy, at a bound of 0 s.
const COPY_RUNS: &str = "a statement that writes stored rows again, of collect, an import, maintain or a prune that was \
                         stopped, did not end in 0 s; the prune removed nothing more";

/// The prune of every event of `synthetic`: a dropped partition, or a `DELETE` by kind.
fn prune_all(by_kind: bool) -> Action {
    if !by_kind {
        return Action::Before {
            month: Month::parse("2024-01").unwrap(),
            since: History::LiveOnly,
        };
    }
    let list = KindList::parse("1,6,7,1111").unwrap();
    Action::Kinds {
        stores: vec![Level::Skip; list.kinds().len()],
        list,
        to: None,
        before: None,
    }
}

// Property (race): no removed event comes back with the copy that a release makes of a cut block, for a dropped partition
// and for a `DELETE`. Its insert reads its rows at its start and writes them at its end. When it runs before the prune,
// the prune says so at its bound and has removed nothing; when it begins between two steps, the prune waits for it. Source
// of truth: `events` by SQL, and the insert that this test holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_removed_event_comes_back_with_a_cut_block() {
    let rows = "SELECT count() FROM events";
    let cut = async || {
        let db = Arc::new(TempDb::without_fsync().await);
        cut_after_its_bodies(&db, &synthetic(4)).await;
        db
    };
    for by_kind in [false, true] {
        let db = cut().await;
        let hold = hold_landing(&db, "events", "kind").await;
        let release = held_release(&db).await;
        let bounded = Hooks::bounded(Duration::ZERO);
        let beside = prune::apply_with(db.store(), prune_all(by_kind), bounded).await;
        let beside = beside.map(|doc| doc.rows).unwrap_err();
        assert_eq!(beside.to_string(), COPY_RUNS, "by kind {by_kind}");
        assert!(ch_count(&db, rows).await >= 4, "by kind {by_kind}");
        drop(hold);
        release.await.unwrap();
        let after = prune::apply_with(db.store(), prune_all(by_kind), Hooks::default()).await;
        assert!(after.unwrap().rows >= 4, "by kind {by_kind}");
        assert_eq!(ch_count(&db, rows).await, 0, "by kind {by_kind}");

        let db = cut().await;
        let mut release = None;
        let begins = async { release = Some(release_beside(&db).await) };
        let hooks = Hooks::awaiting(2, begins);
        let doc = prune::apply_with(db.store(), prune_all(by_kind), hooks).await;
        assert!(doc.unwrap().rows >= 4, "by kind {by_kind}");
        release.unwrap().was_awaited().await;
        assert_eq!(ch_count(&db, rows).await, 0, "by kind {by_kind}");
        while !open_rows(&db).await.is_empty() {
            tick_of(&db).await.unwrap();
        }
        assert_eq!(ch_count(&db, rows).await, 0, "by kind {by_kind}");
    }
}

// Property (race): the copy of a release whose process died goes on in ClickHouse, and its lock is free. A prune finds it
// by its id and waits, also when a `prune --import` of another run has set the job of its run to `failed`, and when the
// run went on, ended and freed its numbers beside it. Source of truth: the insert that this test holds, and `events` by
// SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_waits_for_the_insert_of_a_dead_release() {
    for state in ["running", "failed", "done"] {
        let db = Arc::new(TempDb::without_fsync().await);
        cut_after_its_bodies(&db, &synthetic(4)).await;
        let set = format!("UPDATE job SET state = '{state}' WHERE name = 'import:7'");
        let hold = hold_landing(&db, "events", "kind").await;
        let release = held_release(&db).await;
        release.abort();
        assert!(release.await.unwrap_err().is_cancelled());
        let pg = session(&db).await;
        while !key_is_free(&pg, COPIES).await {}
        db.postgres().batch_execute(&set).await.unwrap();
        if state == "done" {
            let freed = "DELETE FROM open_epoch";
            db.postgres().batch_execute(freed).await.unwrap();
        }
        let hooks = Hooks::bounded(Duration::ZERO);
        let beside = prune::apply_with(db.store(), prune_all(false), hooks).await;
        let beside = beside.map(|doc| doc.rows).unwrap_err();
        assert_eq!(beside.to_string(), COPY_RUNS, "{state}");
        drop(hold);
        let doc = prune::apply_with(db.store(), prune_all(false), Hooks::default()).await;
        assert!(doc.unwrap().rows >= 4, "{state}");
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
    }
}

/// The lock of whoever writes stored rows again, and of a statement that removes rows.
const COPIES: &str = "hashtext('copies')::bigint";

// Property: while a statement removes rows, nothing writes a cut block again. The ticks of maintain wait for nothing and
// free no number; a run that goes on waits. After it the run writes the block and frees the number. Source of truth: the
// lock held here, the rows of `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_block_waits_for_a_removal() {
    let db = Arc::new(TempDb::without_fsync().await);
    let stop = format!("SYSTEM STOP MERGES {}.events", db.name());
    db.clickhouse().query(&stop).execute().await.unwrap();
    cut_after_its_bodies(&db, &synthetic(4)).await;
    let removal = session(&db).await;
    let lock = async |f: &str| {
        let sql = format!("SELECT {f}({COPIES})");
        removal.batch_execute(&sql).await.unwrap();
    };
    let rows = "SELECT count() FROM events";
    lock("pg_advisory_lock").await;
    for _ in 0..3 {
        assert_eq!(tick_of(&db).await.unwrap(), 0);
    }
    let mut goes_on = tokio::spawn({
        let db = Arc::clone(&db);
        async move { drop(import(&db, db.store()).await) }
    });
    tokio::select! {
        _ = &mut goes_on => panic!("the run went on beside a removal"),
        _ = waiting(&db) => {}
    }
    assert_eq!(ch_count(&db, rows).await, 4);
    assert_eq!(open_rows(&db).await.len(), 1);
    lock("pg_advisory_unlock").await;
    goes_on.await.unwrap();
    assert_eq!(ch_count(&db, rows).await, 8);
    assert_eq!(open_rows(&db).await, []);
}

/// `prune --kinds 1,6,7,1111 --to lean`.
fn to_lean() -> Action {
    let list = KindList::parse("1,6,7,1111").unwrap();
    Action::Kinds {
        stores: vec![Level::Lean; list.kinds().len()],
        list,
        to: Some(Poorer::Lean),
        before: None,
    }
}

// Property (race): a `prune --to` takes no pause, and a release that copies a cut block between its two steps has read the
// richer rows. The delete waits for that copy, so no event is richer than the target. Source of truth: `events` by SQL, and
// the insert that this test holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_richer_row_comes_back_with_a_cut_block() {
    let db = Arc::new(TempDb::without_fsync().await);
    cut_after_its_bodies(&db, &synthetic(4)).await;
    let mut release = None;
    let begins = async { release = Some(release_beside(&db).await) };
    let doc = prune::apply_with(db.store(), to_lean(), Hooks::awaiting(2, begins)).await;
    assert!(doc.unwrap().finished.is_empty());
    release.unwrap().was_awaited().await;
    let richer = "SELECT count() FROM events WHERE level = 'full'";
    assert_eq!(ch_count(&db, richer).await, 0);
    assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 4);
}

// Property (race): a merge between the two steps of a `prune --to` keeps the richer row and not its poorer copy. The run
// writes the copy again, so no event is richer than the target after it. Source of truth: `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_between_the_steps_keeps_no_richer_row() {
    let db = Arc::new(TempDb::without_fsync().await);
    cut_after_its_bodies(&db, &synthetic(4)).await;
    let merge = async {
        let sql = "OPTIMIZE TABLE events FINAL";
        db.clickhouse().query(sql).execute().await.unwrap();
    };
    let hooks = Hooks::awaiting(2, merge);
    prune::apply_with(db.store(), to_lean(), hooks)
        .await
        .unwrap();
    let richer = "SELECT count() FROM events WHERE level = 'full'";
    assert_eq!(ch_count(&db, richer).await, 0);
}

/// The copy of a `prune --to` whose process died: it has read its rows and lands them once the returned sender goes. The
/// locks of that process are free.
async fn copy_of_a_dead_prune(db: &Arc<TempDb>) -> tokio::sync::oneshot::Sender<()> {
    let hold = hold_landing(db, "events", "kind").await;
    let mut dead = tokio::spawn({
        let db = Arc::clone(db);
        async move { prune::apply_with(db.store(), to_lean(), Hooks::default()).await }
    });
    tokio::select! {
        _ = waiting(db) => {}
        ended = &mut dead => panic!("no copy waits: {:?}", ended.unwrap().map(|doc| doc.rows)),
    }
    dead.abort();
    assert!(dead.await.unwrap_err().is_cancelled());
    let pg = session(db).await;
    for key in ["hashtext('prune')::bigint", COPIES] {
        while !key_is_free(&pg, key).await {}
    }
    drop_hold(db).await;
    hold
}

// Property (race): the copy of a `prune --to` whose process died goes on in ClickHouse, and the lock `prune` is free. The
// next prune waits for it, so no event that it removes comes back. Source of truth: the copy that this test holds, and
// `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_waits_for_the_copy_of_a_dead_one() {
    let db = Arc::new(TempDb::without_fsync().await);
    cut_after_its_bodies(&db, &synthetic(4)).await;
    let hold = copy_of_a_dead_prune(&db).await;
    let beside = prune::apply_with(db.store(), prune_all(false), Hooks::bounded(Duration::ZERO));
    let beside = beside.await.map(|doc| doc.rows).unwrap_err();
    assert_eq!(beside.to_string(), COPY_RUNS);
    drop(hold);
    let doc = prune::apply_with(db.store(), prune_all(false), Hooks::default());
    assert!(doc.await.unwrap().rows >= 4);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
}

// Property (race): a start of collect waits for a removal, never for the copy that the removal waits for: live stands still
// meanwhile. The copy of a `prune --to` whose process died holds the next prune back, and a start ends beside the two.
// Source of truth: the copy that this test holds, and the prune, which has not ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_waits_for_no_copy() {
    let db = Arc::new(TempDb::without_fsync().await);
    cut_after_its_bodies(&db, &synthetic(4)).await;
    let hold = copy_of_a_dead_prune(&db).await;
    let pg = session(&db).await;
    let mut prune = tokio::spawn({
        let db = Arc::clone(&db);
        async move { prune::apply_with(db.store(), prune_all(false), Hooks::default()).await }
    });
    while key_is_free(&pg, COPIES).await {}
    db.writer().await.complete_journal().await.unwrap();
    assert!(!prune.is_finished(), "{:?}", (&mut prune).await);
    drop(hold);
    assert!(prune.await.unwrap().unwrap().rows >= 4);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
}

// Property: a power cut in the middle of the call of a block takes its bodies and not its sightings, as the kernel writes
// the files in its own order. Until the import goes on, and after `maintain` has freed its number, no id of the block is
// known, so a copy of a relay is stored. Source of truth: the known read, the one that collect itself asks.
#[tokio::test]
async fn bodies_of_a_block_that_a_cut_took_are_not_known() {
    let mut db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let (answer, answers) = std::sync::mpsc::channel::<Result<(), String>>();
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let called = Arc::clone(&calls);
    db.sync_with(move || {
        called.fetch_add(1, Ordering::SeqCst);
        answers.recv().unwrap()
    });
    let events = synthetic(6);
    let mut run = import(&db, db.store()).await;
    let of = block(&events, relay);
    let task = tokio::spawn(async move {
        let _ = run.block(of, |_| Checkpoint::new()).await;
    });
    while calls.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    for table in [
        "events",
        "by_arrival",
        "id_index",
        "tags",
        "by_time",
        "by_author",
    ] {
        let sql = format!("TRUNCATE TABLE {table}");
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    for _ in 0..8 {
        answer.send(Ok(())).unwrap();
    }
    let now = UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
    while !open_rows(&db).await.is_empty() {
        db.store().free_stopped_writers(now).await.unwrap();
        db.store()
            .disk()
            .sync(db.store().disk().since())
            .await
            .unwrap();
    }
    let keys: Vec<_> = events
        .iter()
        .map(bigbrotr_store::dedupe::fallback::Key::of)
        .collect();
    let all = bigbrotr_core::doc::Provenance::All;
    let known = bigbrotr_store::dedupe::known::stored(db.store(), all, &keys).await;
    let bodies = ch_count(&db, "SELECT count() FROM events").await;
    assert_eq!((known.unwrap().len(), bodies), (0, 0));
}

/// The first part of each of `hosts` and `relays`, which a failed call left in the page cache alone, goes away.
async fn lose_the_first_copies(db: &TempDb) {
    for table in ["hosts", "relays"] {
        let part: String = db
            .clickhouse()
            .query(
                "SELECT name FROM system.parts WHERE database = currentDatabase() AND active AND table = ? \
                 ORDER BY min_block_number LIMIT 1",
            )
            .bind(table)
            .fetch_one()
            .await
            .unwrap();
        let sql = format!("ALTER TABLE {table} DROP PART '{part}'");
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

// Property: the first block of a source copies each relay that the source names, and the blocks beside it count on that.
// When the call of that block fails, all of them go again and not those alone that it cites: with the first copies gone,
// each relay and each host of the source is there. Source of truth: the registry, and the two tables by SQL.
#[tokio::test]
async fn a_failed_call_copies_the_relays_of_the_source_again() {
    let mut db = TempDb::without_fsync().await;
    let relays = relays(&db, 3).await;
    let mut failed = false;
    db.sync_with(move || match std::mem::replace(&mut failed, true) {
        false => Err("a test disk that fails".to_owned()),
        true => Ok(()),
    });
    for table in ["hosts", "relays"] {
        let stop = format!("SYSTEM STOP MERGES {}.{table}", db.name());
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let events = synthetic(4);
    let mut run = import(&db, db.store()).await;
    run.brings(relays.iter().copied());
    for (events, relay) in events.chunks(2).zip(&relays) {
        let done = run.block(block(events, *relay), |_| Checkpoint::new());
        done.await.unwrap();
    }
    run.finish().await.unwrap();
    lose_the_first_copies(&db).await;
    let hosts = pg_count(&db, "SELECT count(DISTINCT host) FROM relay").await;
    assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM relays").await, 3);
    assert_eq!(
        ch_count(&db, "SELECT uniqExact(id) FROM hosts").await,
        u64::try_from(hosts).unwrap()
    );
}

// Property: live makes no call, so it takes no body for stored that an import has not put onto the disk: a power cut
// could take the body and leave the sighting of live, and the id would stay known. Such a copy of live goes in with its
// body, and one whose block is acknowledged without. Source of truth: `by_arrival` by SQL, which has one row for each
// body that a writer wrote.
#[tokio::test]
async fn live_counts_on_no_body_of_an_open_block() {
    let mut db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let (answer, answers) = std::sync::mpsc::channel::<Result<(), String>>();
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let called = Arc::clone(&calls);
    db.sync_with(move || {
        called.fetch_add(1, Ordering::SeqCst);
        answers.recv().unwrap()
    });
    let events = synthetic(4);
    let mut run = import(&db, db.store()).await;
    let (first, second) = (block(&events[..2], relays[0]), &events[2..]);
    let second = block(second, relays[0]);
    answer.send(Ok(())).unwrap();
    answer.send(Ok(())).unwrap();
    run.block(first, |_| Checkpoint::new()).await.unwrap();
    let task = tokio::spawn(async move {
        run.block(second, |_| Checkpoint::new()).await.unwrap();
        run
    });
    while calls.load(Ordering::SeqCst) < 3 {
        tokio::task::yield_now().await;
    }
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 4);

    let mut live = db.writers().await.live;
    let mut epoch = testkit::epoch(0);
    for e in &events {
        epoch.push(known_copy_at(e, relays[1], 1, Level::Full), Seen::Unsure);
    }
    testkit::seal(&mut epoch, SEAL_MS, SEAL_MS);
    testkit::commit(&mut live, &mut epoch).await.unwrap();
    let number = pg_count(&db, "SELECT max(epoch) FROM batch WHERE writer = 'live'").await;
    let of_live = arrivals(&db).await;
    let of_live = of_live
        .into_iter()
        .filter(|(epoch, _)| i64::try_from(*epoch) == Ok(number));
    let want = arrived(u64::try_from(number).unwrap(), &events[2..]);
    assert_eq!(of_live.collect::<Vec<_>>(), want);
    for _ in 0..8 {
        answer.send(Ok(())).unwrap();
    }
    task.await.unwrap().finish().await.unwrap();
}
