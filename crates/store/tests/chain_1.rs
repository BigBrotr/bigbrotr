//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{Access, Event, Kind, KindPolicy, Level, Method, Received, RelayId};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::{Key, resolve};
use bigbrotr_store::testkit::{self, INSERT_INTO, TempDb};
use bigbrotr_store::writer::{Ack, Change, ReadingRows};
use sha2::{Digest, Sha256};

use chain_common::*;

/// The log lines of the writer, read by the subscriber of this test binary: each line with its level, its message, its
/// fields and the `id` of the `epoch` span around it (docs/spec/code.md#logs). The tests of the binary run at once,
/// each on its own thread with a runtime of one thread, so each thread keeps its own lines.
mod log {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};
    use std::fmt::Debug;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, Once};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::subscriber::Interest;
    use tracing::{Event, Level, Metadata, Subscriber};

    /// The message of the line of an acknowledged epoch.
    pub(crate) const ACKNOWLEDGED: &str = "epoch acknowledged";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct Line {
        pub(crate) level: Level,
        pub(crate) msg: String,
        /// Each field by name: `Some` for an unsigned number, `None` for any other value (text, error, debug form).
        pub(crate) fields: BTreeMap<&'static str, Option<u64>>,
        /// The `id` of the innermost `epoch` span around the line.
        pub(crate) epoch: Option<u64>,
    }

    /// Takes the lines of this thread written since the last call; the first call sets the subscriber. Not a
    /// subscriber per test (`set_default`, `WithSubscriber`): with one alive and no other, tracing-core 0.1.36 asks
    /// only the subscriber of the thread where a line is first written, and caches "never" for every thread.
    pub(crate) fn take() -> Vec<Line> {
        static SET: Once = Once::new();
        SET.call_once(|| tracing::subscriber::set_global_default(Lines::default()).unwrap());
        LINES.with(|l| std::mem::take(&mut *l.borrow_mut()))
    }

    /// The lines of acknowledged epochs that this thread wrote since the last `take`.
    pub(crate) fn take_acknowledged() -> Vec<Line> {
        take()
            .into_iter()
            .filter(|l| l.msg == ACKNOWLEDGED)
            .collect()
    }

    thread_local! {
        static LINES: RefCell<Vec<Line>> = const { RefCell::new(Vec::new()) };
        /// The spans that this thread is in now.
        static ENTERED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    }

    #[derive(Default)]
    struct Fields {
        values: BTreeMap<&'static str, Option<u64>>,
        msg: String,
    }

    impl Visit for Fields {
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.values.insert(field.name(), Some(value));
        }

        fn record_i64(&mut self, field: &Field, value: i64) {
            self.values.insert(field.name(), u64::try_from(value).ok());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == "message" {
                self.msg = format!("{value:?}");
            } else {
                self.values.insert(field.name(), None);
            }
        }
    }

    #[derive(Default)]
    struct Lines {
        next: AtomicU64,
        /// Each span by id: its name and the `id` field of an `epoch` span. A test opens a few, so none is removed.
        spans: Mutex<HashMap<u64, (&'static str, Option<u64>)>>,
    }

    impl Subscriber for Lines {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
            Interest::always()
        }

        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, attrs: &Attributes<'_>) -> Id {
            let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
            let mut fields = Fields::default();
            attrs.record(&mut fields);
            let epoch = fields.values.get("id").copied().flatten();
            self.spans
                .lock()
                .unwrap()
                .insert(id, (attrs.metadata().name(), epoch));
            Id::from_u64(id)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            let spans = self.spans.lock().unwrap();
            let epoch = ENTERED.with(|e| {
                e.borrow()
                    .iter()
                    .rev()
                    .find_map(|id| match spans.get(id) {
                        Some(("epoch", id)) => Some(*id),
                        _ => None,
                    })
                    .flatten()
            });
            LINES.with(|l| {
                l.borrow_mut().push(Line {
                    level: *event.metadata().level(),
                    msg: fields.msg,
                    fields: fields.values,
                    epoch,
                });
            });
        }

        fn enter(&self, span: &Id) {
            ENTERED.with(|e| e.borrow_mut().push(span.into_u64()));
        }

        fn exit(&self, span: &Id) {
            ENTERED.with(|e| {
                let mut e = e.borrow_mut();
                if let Some(at) = e.iter().rposition(|&id| id == span.into_u64()) {
                    e.remove(at);
                }
            });
        }
    }
}

/// The one line of an acknowledged epoch that a commit acknowledged with `ack` writes: at debug level, in the span of
/// its epoch, and with no field but the rows of its `batch` row and the chain milliseconds of `ack`. The `chain_ms` of
/// the `batch` row is not the source: after a lost answer it is that of the first attempt, and the `Ack` that of the
/// retry.
async fn ack_line(db: &TempDb, ack: &Ack) -> log::Line {
    let row = db
        .postgres()
        .query_one(
            "SELECT epoch, rows FROM batch WHERE epoch = $1",
            &[&i64::try_from(ack.epoch).unwrap()],
        )
        .await
        .unwrap();
    let n = |i: usize| u64::try_from(row.get::<_, i64>(i)).unwrap();
    log::Line {
        level: tracing::Level::DEBUG,
        msg: log::ACKNOWLEDGED.to_owned(),
        fields: [
            ("chain_ms", Some(u64::from(ack.chain_ms))),
            ("rows", Some(n(1))),
        ]
        .into(),
        epoch: Some(n(0)),
    }
}

// Property: a commit that an engine refuses at any step of the chain writes no line of an acknowledged epoch; the
// retry that is acknowledged writes exactly one, at debug level, in the span of its epoch, whose fields are the rows
// of its `batch` row and the chain milliseconds of its `Ack`, both numbers, and nothing else. A step is a case, with an
// epoch of its own events and relays on one pair.
// Source of truth: the `batch` row of the epoch, read by SQL; docs/spec/code.md#logs (the span `epoch{id}`, no
// Nostr bytes in logs).
#[tokio::test]
async fn ack_line_follows_the_transaction() {
    const EVENTS: usize = 20;
    let db = TempDb::without_fsync().await;
    let mut w = db.writer().await;
    let mut t = Cases::default();
    let events = synthetic(EVENTS * STEPS.len());
    for (n, (step, events)) in (1..).zip(STEPS.into_iter().zip(events.chunks(EVENTS))) {
        t.case(step);
        let relays = relays_of(&db, &format!("step{n}.example.com"), 2).await;
        let epoch = walk(n, events, &relays, 0);
        refuse(&db, step).await;
        log::take();
        t.ok(w.commit(&epoch).await.is_err(), "the commit passed");
        t.eq(log::take_acknowledged(), []);
        allow(&db, step).await;
        let ack = w.commit(&epoch).await.unwrap();
        t.eq(log::take_acknowledged(), [ack_line(&db, &ack).await]);
    }
}

// Property: the inserts of one commit run in the order of the chain: hosts and relays, then by_arrival, then one insert
// of events, which makes one part for each month partition, then presence_changes and the four locators, then readings:
// each starts after the one before finished, so what a row speaks of is there before it. Source of truth: the query log
// of ClickHouse (start and end of every INSERT of the user collect in this database) and its part log (the partition and
// rows of the parts of each INSERT, as the DDL partitions them).
#[tokio::test]
async fn chain_order_events_first() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 3).await;
    // synthetic is in 2023-11 (from 1_700_000_000, 2023-11-14); every third event goes to 2023-12 (from
    // 1_702_000_000, 2023-12-08) with the id of its new content.
    let mut events = synthetic(120);
    for (e, at) in events.iter_mut().step_by(3).zip(1_702_000_000..) {
        e.created_at = at;
        e.id = e.computed_id();
    }
    db.writer()
        .await
        .commit(&walk_of(
            testkit::epoch(1),
            &events,
            &relays,
            1_000,
            known_copy,
        ))
        .await
        .unwrap();
    // hosts, relays, by_arrival, events, presence_changes, the four locators, readings (`TempDb::query_log`).
    let log: Vec<(String, i64, i64, String)> = db
        .query_log(
            &format!(
                "SELECT {INSERT_INTO}, toUnixTimestamp64Micro(query_start_time_microseconds), \
                 toUnixTimestamp64Micro(event_time_microseconds), query_id FROM system.query_log \
                 WHERE current_database = ? AND endsWith(user, '_collect') AND query_kind = 'Insert' \
                 AND type = 'QueryFinish'"
            ),
            10,
        )
        .await;
    let of = |t: &str| -> Vec<(i64, i64)> {
        log.iter()
            .filter(|(table, ..)| table == t)
            .map(|(_, s, e, _)| (*s, *e))
            .collect()
    };
    let span = |tables: &[&str]| -> (i64, i64) {
        let all: Vec<(i64, i64)> = tables.iter().flat_map(|t| of(t)).collect();
        assert!(!all.is_empty(), "{tables:?}: no insert");
        (
            all.iter().map(|x| x.0).min().unwrap(),
            all.iter().map(|x| x.1).max().unwrap(),
        )
    };
    assert_eq!(of("events").len(), 1, "{log:?}");
    let mut parts: Vec<(String, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT partition_id, count(), sum(rows) FROM system.part_log \
             WHERE database = ? AND table = 'events' AND event_type = 'NewPart' AND query_id IN ? \
             GROUP BY partition_id",
        )
        .bind(db.name())
        .bind(
            log.iter()
                .filter(|(table, ..)| table == "events")
                .map(|(.., q)| q.as_str())
                .collect::<Vec<_>>(),
        )
        .fetch_all()
        .await
        .unwrap();
    parts.sort();
    assert_eq!(
        parts,
        vec![("202311".to_owned(), 1, 80), ("202312".to_owned(), 1, 40)],
        "{log:?}"
    );
    let hosts_step = span(&["hosts"]);
    let relays_step = span(&["relays"]);
    let bodies = span(&["by_arrival", "events"]);
    let parallel = span(&[
        "presence_changes",
        "id_index",
        "tags",
        "by_time",
        "by_author",
    ]);
    let readings_step = span(&["readings"]);
    assert!(hosts_step.1 <= relays_step.0, "{log:?}");
    assert!(relays_step.1 <= bodies.0, "{log:?}");
    assert!(bodies.1 <= parallel.0, "{log:?}");
    assert!(parallel.1 <= readings_step.0, "{log:?}");
    assert_eq!(log.len(), 10, "one insert per table: {log:?}");
}

// Property: the same epoch committed twice leaves the record of one commit: equal FINAL counts and rows, and no
// copy twice. Source of truth: the dump after one commit, and the raw rows that a merge would join.
#[tokio::test]
async fn epoch_retry_is_idempotent() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 4).await;
    let epoch = walk(1, &synthetic(150), &relays, 1_000);
    let mut w = db.writer().await;
    let first = w.commit(&epoch).await.unwrap();
    let once = dump(&db).await;
    let second = w.commit(&epoch).await.unwrap();
    assert_eq!((first.epoch, first.rows), (second.epoch, second.rows));
    assert_eq!(dump(&db).await, once);
    assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 150);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes FINAL").await,
        150 * 4
    );
    // The two commits wrote every row twice; the merge keeps one of each.
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes").await,
        2 * 150 * 4
    );
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
}

// Property: an epoch that is in no journal is acknowledged only after two good syncs of the disk, one after its bodies and
// one after its last row: when the second one fails all its rows are in ClickHouse, and no batch row, no cursor and no
// acknowledgement. An epoch of live waits for none, and after each failed one it is sent again whole from its journal, as
// the disk can have lost any of its rows. Source of truth: the rows in both engines, and the calls counted here.
#[tokio::test]
async fn an_epoch_waits_for_the_disk() {
    let mut db = TempDb::without_fsync().await;
    let calls = Arc::new(AtomicU32::new(0));
    let called = Arc::clone(&calls);
    db.sync_with(move || match called.fetch_add(1, Ordering::SeqCst) {
        1..=3 => Err("a test disk that fails".to_owned()),
        _ => Ok(()),
    });
    for table in ["events", "presence_changes"] {
        let stop = format!("SYSTEM STOP MERGES {table}");
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let relays = relays(&db, 2).await;
    let epoch = walk(1, &synthetic(60), &relays, 1_000);
    let raw = "SELECT count() FROM presence_changes";
    let of_locators =
        "SELECT count() FROM (SELECT id8 FROM id_index UNION ALL SELECT id8 FROM by_arrival)";
    let mut w = db.writer().await;
    let told = w.commit(&epoch).await.unwrap_err().to_string();
    assert!(told.contains("a test disk that fails"), "{told}");
    assert_eq!(ch_count(&db, raw).await, 120);
    assert_eq!(ch_count(&db, of_locators).await, 120);
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
    assert_eq!(db.store().cursor(relays[0]).await.unwrap(), None);

    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, w, acks));
    let mut map = bigbrotr_store::dedupe::Recent::default();
    let event = &synthetic(61)[60];
    let a = copy(event, relays[0], 1_796_860_000_000);
    let seen = map.enter(&a, 0);
    tx.send(Item::Copy(a, seen, permit())).await.unwrap();
    drop(tx);
    chain.await.unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert!(ack.borrow().is_some());
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    let id = format!("WHERE id = unhex('{}')", hex::encode(event.id.0));
    let bodies = format!("SELECT count() FROM events {id}");
    assert_eq!(ch_count(&db, &bodies).await, 3);
    let one = format!("{raw} {id}");
    assert_eq!(ch_count(&db, &one).await, 3);
    assert_eq!(
        ch_count(&db, &format!("SELECT count() FROM ({one} GROUP BY ALL)")).await,
        1
    );
}

// Property: a cursor moves only with the acknowledgement of its epoch: a failure at any step leaves it where the
// last acknowledged epoch put it. Source of truth: the cursor row in PostgreSQL, read by the test.
#[tokio::test]
async fn cursor_moves_only_after_ack() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let events = synthetic(60);
    let mut w = db.writer().await;
    w.commit(&walk(1, &events[..30], &relays, 1_000))
        .await
        .unwrap();
    let first = i64::try_from(events[..30].iter().map(|e| e.created_at).min().unwrap()).unwrap();
    let moved = walk(2, &events[30..], &relays, 2_000);
    let second = i64::try_from(events[30..].iter().map(|e| e.created_at).min().unwrap()).unwrap();
    assert_ne!(first, second);
    for step in ["readings", "batch"] {
        refuse(&db, step).await;
        assert!(w.commit(&moved).await.is_err(), "{step}");
        for &r in &relays {
            assert_eq!(db.store().cursor(r).await.unwrap(), Some(first), "{step}");
        }
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM batch WHERE epoch = 2").await,
            0
        );
        allow(&db, step).await;
    }
    let ack = w.commit(&moved).await.unwrap();
    assert_eq!(ack.epoch, 2);
    for &r in &relays {
        assert_eq!(db.store().cursor(r).await.unwrap(), Some(second));
    }
}

// Property: `run` commits every item it was sent (copies, an announced id, a reading with a change of its cursor),
// and passes back the acknowledgement of the last one; it returns when the sender closes. Source of truth: the rows in
// both engines.
#[tokio::test]
async fn run_commits_every_item() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 3).await;
    let events = synthetic(90);
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
    let mut map = bigbrotr_store::dedupe::Recent::default();
    for (i, e) in events.iter().enumerate() {
        let r = relays[i % 3];
        let a = copy(e, r, 1_796_860_000_000);
        let seen = map.enter(&a, 0);
        tx.send(bigbrotr_store::chain::Item::Copy(a, seen, permit()))
            .await
            .unwrap();
    }
    // The first event, announced by the relay after the one that served it.
    tx.send(bigbrotr_store::chain::Item::Announced {
        id: map.known_id(&events[0].id).unwrap(),
        relay: relays[1],
        access: Access::Anon,
        recv_ms: 1_796_860_000_000,
    })
    .await
    .unwrap();
    let window = around(&events);
    tx.send(Item::Reading(
        Box::new(read(relays[1], window, 0)),
        Change::Set(42),
    ))
    .await
    .unwrap();
    drop(tx);
    chain.await.unwrap().unwrap();
    let last = ack.borrow().unwrap();
    assert_eq!(
        i64::try_from(last.epoch).unwrap(),
        pg_count(&db, "SELECT max(epoch) FROM batch").await
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 90);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes FINAL").await,
        91
    );
    assert_eq!(
        ch_count(
            &db,
            &format!(
                "SELECT count() FROM presence_changes FINAL WHERE method = 'neg' AND relay = {}",
                relays[1].0
            )
        )
        .await,
        1
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM readings FINAL").await, 1);
    assert_eq!(db.store().cursor(relays[1]).await.unwrap(), Some(42));
    assert_eq!(copies_without_event(&db).await, 0);
}

// Property: W is the watermark of the producer, never the time of the seal: each epoch takes the highest
// `Item::Watermark` received before its seal, 0 before any, so W never claims a copy received after it. Source of truth:
// the watermarks the test sends.
#[tokio::test]
async fn run_takes_w_from_the_producer() {
    use bigbrotr_store::chain::Item;
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(2);
    let runs = [
        // No watermark yet: W is 0.
        (
            vec![Item::Copy(
                copy(&events[0], relay, START + 100),
                Seen::New,
                permit(),
            )],
            0,
        ),
        // A copy received after the last watermark is in the epoch, but W stays below it; a lower watermark is
        // ignored.
        (
            vec![
                Item::Watermark(START + 200),
                Item::Copy(copy(&events[1], relay, START + 300), Seen::New, permit()),
                Item::Watermark(START + 150),
            ],
            START + 200,
        ),
    ];
    for (items, w) in runs {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
        for item in items {
            tx.send(item).await.unwrap();
        }
        drop(tx);
        chain.await.unwrap().unwrap();
        assert_eq!(ack.borrow().unwrap().w_ms, w);
        assert_eq!(
            pg_count(
                &db,
                "SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch ORDER BY epoch DESC LIMIT 1"
            )
            .await,
            w
        );
    }
}

// Property: a row that cites a relay with no registry row is refused before any insert. Source of truth: the
// empty tables.
#[tokio::test]
async fn unknown_relay_is_refused() {
    let db = TempDb::without_fsync().await;
    let mut epoch = testkit::epoch(1);
    epoch.push(copy(&synthetic(1)[0], RelayId(77), 1), Seen::New);
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    let e = db.writer().await.commit(&epoch).await.unwrap_err();
    assert_eq!(e.to_string(), "relay 77 is not in the registry");
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
}

/// The columns of a body row that a test compares, in the order of `Body`.
const BODY: &str =
    "hex(id) AS id, toString(level) AS level, ins, content, content_len, tags, hex(sig) AS sig";

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
struct Body {
    id: String,
    level: String,
    ins: u16,
    content: String,
    content_len: u32,
    tags: Vec<Vec<String>>,
    sig: String,
}

impl Body {
    /// The row of `e` with every field kept.
    fn of(e: &Event, level: &str, ins: u16) -> Body {
        Body {
            id: hex::encode_upper(e.id.0),
            level: level.to_owned(),
            ins,
            content: e.content.clone(),
            content_len: u32::try_from(e.content.len()).unwrap(),
            tags: e.tags.clone(),
            sig: hex::encode_upper(e.sig),
        }
    }
}

// Property: a `lean` row and then a `full` row of the same id, the second in an epoch of a later day with the stored
// `ins` that the fallback read gives, leave one `full` row with the first `ins` in `events FINAL`, with every field of
// the event: with and without a merge between the two epochs, and with the `full` epoch sent twice. Source of truth:
// the version rule of data.md#events (`ver = 65536 × level + (65535 − ins)`) computed by the test, and the event.
#[tokio::test]
async fn lean_row_replaced_by_full() {
    const LATER_MS: i64 = SEAL_MS + 3 * 86_400_000;
    for merge in [false, true] {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let e = synthetic(1).remove(0);
        assert!(!e.content.is_empty() && !e.tags.is_empty());
        let mut w = db.writer().await;
        let mut lean = testkit::epoch(1);
        lean.push(copy_at(&e, relays[0], Level::Lean), Seen::New);
        testkit::seal(&mut lean, SEAL_MS, W_MS);
        w.commit(&lean).await.unwrap();
        if merge {
            db.clickhouse()
                .query("OPTIMIZE TABLE events FINAL")
                .execute()
                .await
                .unwrap();
        }
        let found = resolve(db.store(), &[Key::of(&e)]).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ins, SEAL_DAY);
        let mut full = testkit::epoch(2);
        full.push_stored(copy_at(&e, relays[1], Level::Full), found[0].ins);
        testkit::seal(&mut full, LATER_MS, LATER_MS);
        w.commit(&full).await.unwrap();
        w.commit(&full).await.unwrap();
        // Both rows before any merge: the full rows carry the first insert day.
        // The rows before any merge of the second epoch: every row carries the first insert day.
        let raw: Vec<(String, u16, u32)> = db
            .clickhouse()
            .query("SELECT toString(level), ins, ver FROM events ORDER BY ALL")
            .fetch_all()
            .await
            .unwrap();
        let ver = |level: u32, ins: u16| 65_536 * level + (65_535 - u32::from(ins));
        assert_eq!(
            raw,
            [
                ("full".to_owned(), SEAL_DAY, ver(30, SEAL_DAY)),
                ("full".to_owned(), SEAL_DAY, ver(30, SEAL_DAY)),
                ("lean".to_owned(), SEAL_DAY, ver(20, SEAL_DAY)),
            ],
            "merge {merge}"
        );
        let kept: Vec<Body> = db
            .clickhouse()
            .query(&format!("SELECT {BODY} FROM events FINAL"))
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(kept, [Body::of(&e, "full", SEAL_DAY)], "merge {merge}");
        // Each copy has its row, on the day of its epoch.
        let copies: Vec<(u32, u16)> = db
            .clickhouse()
            .query("SELECT relay, insert_day FROM presence_changes FINAL ORDER BY relay")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            copies,
            [(relays[0].0, SEAL_DAY), (relays[1].0, SEAL_DAY + 3)]
        );
    }
}

mod writer {
    use super::*;

    // Property: the `pos` statement of a start sets the live `pos` of each relay to the earliest of the time W less
    // the longest that a dead socket goes unseen, its `pinned` time and its `pos`: a relay with no cursor row or no position
    // gets the first, an older gap keeps its start, a `pinned` time before it wins and stays. A relay outside the run with a cursor gets the same, and is not returned.
    // With no `batch` row of collect, or with only rows of `w` 0, nothing is written. Source of truth:
    // docs/spec/collect.md#live (the `pos` statement), the `cursor` rows read by SQL against the values the test set.
    #[tokio::test]
    async fn live_gaps_take_the_earliest() {
        const UNHEARD: std::time::Duration = std::time::Duration::from_secs(180);
        const FROM: i64 = W_MS - 180_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 6).await;
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let pg = db.postgres();
        // r[0] no position; r[1] a gap 100 ms before `FROM`; r[2] `pinned` before it; r[3] `pinned` after W; r[4] no row;
        // r[5] outside the run, with no position.
        for (relay, pos, pinned) in [
            (r[0], None, None),
            (r[1], Some(FROM - 100), None),
            (r[2], Some(FROM - 100), Some(FROM - 200)),
            (r[3], None, Some(W_MS + 1)),
            (r[5], None, None),
        ] {
            pg.execute(
                "INSERT INTO cursor (relay, pos, pinned) VALUES ($1, $2, $3)",
                &[&key(relay), &pos, &pinned],
            )
            .await
            .unwrap();
        }
        let run = &r[..5];
        let before = live_cursors(&db).await;
        let mut w = db.writer().await;
        assert_eq!(w.live_gaps(run, UNHEARD).await.unwrap(), HashMap::new());
        let mut zero = testkit::epoch(1);
        testkit::seal(&mut zero, SEAL_MS, 0);
        w.commit(&zero).await.unwrap();
        assert_eq!(w.live_gaps(run, UNHEARD).await.unwrap(), HashMap::new());
        assert_eq!(live_cursors(&db).await, before);

        let mut epoch = testkit::epoch(2);
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        w.commit(&epoch).await.unwrap();
        let want = HashMap::from([
            (r[0], FROM),
            (r[1], FROM - 100),
            (r[2], FROM - 200),
            (r[3], FROM),
            (r[4], FROM),
        ]);
        assert_eq!(w.live_gaps(run, UNHEARD).await.unwrap(), want);
        assert_eq!(
            live_cursors(&db).await,
            vec![
                (key(r[0]), Some(FROM), None),
                (key(r[1]), Some(FROM - 100), None),
                (key(r[2]), Some(FROM - 200), Some(FROM - 200)),
                (key(r[3]), Some(FROM), Some(W_MS + 1)),
                (key(r[4]), Some(FROM), None),
                (key(r[5]), Some(FROM), None),
            ]
        );
    }

    /// The cursors: relay, `pos`, `pinned`, by relay.
    async fn live_cursors(db: &TempDb) -> Vec<(i32, Option<i64>, Option<i64>)> {
        db.postgres()
            .query("SELECT relay, pos, pinned FROM cursor ORDER BY relay", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }

    // Property: an epoch sealed at 23:59:59.900 UTC and committed on a later day carries the day of the seal in
    // `ins` on every row and in its `batch` row, also when its rows were pushed before the seal. Source of truth:
    // ClickHouse toDate of the seal time in UTC.
    #[tokio::test]
    async fn ins_is_the_seal_day() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let day: u16 = db
            .clickhouse()
            .query("SELECT toUInt16(toDate(fromUnixTimestamp64Milli(?, 'UTC')))")
            .bind(SEAL_MS)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(day, SEAL_DAY);
        let today: u16 = db
            .clickhouse()
            .query("SELECT toUInt16(today())")
            .fetch_one()
            .await
            .unwrap();
        assert!(today > day);
        // The rows enter an open epoch, which is sealed after them, as in the chain.
        let walked = walk(2, &synthetic(30), &relays, 1_000);
        let mut epoch = testkit::epoch(1);
        for (i, e) in synthetic(30).iter().enumerate() {
            epoch.push(copy(e, relays[i % 2], 5), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let mut w = db.writer().await;
        w.commit(&epoch).await.unwrap();
        w.commit(&walked).await.unwrap();
        for (table, column) in [
            ("events", "ins"),
            ("presence_changes", "insert_day"),
            ("readings", "insert_day"),
        ] {
            let days: Vec<u16> = db
                .clickhouse()
                .query(&format!("SELECT DISTINCT {column} FROM {table}"))
                .fetch_all()
                .await
                .unwrap();
            assert_eq!(days, [day], "{table}");
        }
        assert!(ch_count(&db, "SELECT count() FROM tags").await > 0);
        let batch: Vec<i32> = db
            .postgres()
            .query("SELECT DISTINCT ins FROM batch", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(batch, [i32::from(day)]);
    }

    // Property: inside one epoch an id has one body row, whatever the number of copies; a known id writes only its
    // copy; a lean row keeps no content and a meta row no signature or content, and none of the tags `t`.
    // Source of truth: the rows of events and presence_changes read by the test, and NIP-01 for the stored fields.
    #[tokio::test]
    async fn one_body_per_id_and_levels() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let events = synthetic(9);
        let mut epoch = testkit::epoch(1);
        for &r in &relays {
            epoch.push(copy(&events[0], r, 9), Seen::New);
        }
        let known = copy(&events[1], relays[0], 9);
        let sig8 = Some(known.fingerprint());
        epoch.push(known, Seen::Known { sig8 });
        for (e, level) in [(&events[3], Level::Lean), (&events[6], Level::Meta)] {
            let raw = e.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let r = Received {
                relay: relays[0],
                method: Method::Live,
                access: bigbrotr_core::Access::Anon,
                raw: raw.into(),
                recv_ms: 9,
                permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
            };
            epoch.push(
                admit(&r, &KindPolicy::all(level), 1 << 20, |_| None).unwrap(),
                Seen::Unsure,
            );
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        let bodies: Vec<(String, String, u32, String, u64, String)> = db
            .clickhouse()
            .query(
                "SELECT hex(id), content, content_len, toString(level), length(tags), hex(sig) FROM events ORDER BY id",
            )
            .fetch_all()
            .await
            .unwrap();
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
        let row = |e: &Event, content: &str, level: &str, tags: usize, sig: String| {
            (
                hex(&e.id.0),
                content.to_owned(),
                u32::try_from(e.content.len()).unwrap(),
                level.to_owned(),
                u64::try_from(tags).unwrap(),
                sig,
            )
        };
        let (full, lean, meta) = (&events[0], &events[3], &events[6]);
        let mut want = vec![
            row(full, &full.content, "full", full.tags.len(), hex(&full.sig)),
            row(lean, "", "lean", lean.tags.len(), hex(&lean.sig)),
            row(meta, "", "meta", 0, "0".repeat(128)),
        ];
        want.sort();
        assert_eq!(bodies, want);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM presence_changes").await,
            6
        );
        // synthetic gives the tag ["t", "replay"] to events 0, 3 and 6: the meta row has none.
        assert_eq!(full.tags, [["t", "replay"]]);
        assert_eq!(meta.tags, full.tags);
        let tagged: HashSet<String> = db
            .clickhouse()
            .query("SELECT hex(id4) FROM tags")
            .fetch_all::<String>()
            .await
            .unwrap()
            .into_iter()
            .collect();
        let want: HashSet<String> = [hex(&full.id.0[..4]), hex(&lean.id.0[..4])].into();
        assert_eq!(tagged, want);
    }

    // Property: at `meta` an event keeps the first `d` tag of an addressable kind and the first `expiration` tag, each
    // as its name and value, whatever the value is, and no other tag; the locator `tags` holds a row for each kept `d`
    // with a value, and none for `expiration`, which is no single letter. Source of truth: docs/spec/data.md#levels,
    // applied by hand to the tags below, and the rows read by SQL.
    #[tokio::test]
    async fn meta_keeps_two_tags() {
        type Case = (u16, &'static [&'static [&'static str]], &'static str);
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let cases: [Case; 9] = [
            (
                30_023,
                &[
                    &["e", "aa"],
                    &["d", "v"],
                    &["p", "bb"],
                    &["expiration", "1796774400"],
                ],
                r#"[["d","v"],["expiration","1796774400"]]"#,
            ),
            (
                1,
                &[&["expiration", "1796774400"], &["t", "x"]],
                r#"[["expiration","1796774400"]]"#,
            ),
            (1, &[&["e", "aa"], &["d", "v"]], "[]"),
            (10_002, &[&["d", "v"], &["r", "wss://relay.example"]], "[]"),
            (30_000, &[&["e", "aa"]], "[]"),
            (30_001, &[&["d", ""], &["t", "x"]], r#"[["d",""]]"#),
            (30_002, &[&["d"], &["d", "b"]], r#"[["d"]]"#),
            (30_003, &[&["d", "a", "c"], &["d", "b"]], r#"[["d","a"]]"#),
            (
                39_999,
                &[&["expiration", "soon"], &["expiration", "1796774400"]],
                r#"[["expiration","soon"]]"#,
            ),
        ];
        let key = bigbrotr_replay::fixtures::keys()[0];
        let mut epoch = testkit::epoch(1);
        let mut want = Vec::new();
        for (n, (kind, tags, kept)) in (0u64..).zip(cases) {
            let tags = tags
                .iter()
                .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
                .collect();
            let at = 1_796_770_000 + n;
            let e =
                bigbrotr_replay::fixtures::signed(&key, at, Kind(kind), tags, "text".to_owned());
            epoch.push(copy_at(&e, relay, Level::Meta), Seen::New);
            want.push((
                at,
                kind,
                "meta".to_owned(),
                String::new(),
                4,
                kept.to_owned(),
            ));
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        let rows: Vec<(u64, u16, String, String, u32, String)> = db
            .clickhouse()
            .query(
                "SELECT created_at, kind, toString(level), content, content_len, toJSONString(tags) FROM events \
                 ORDER BY created_at",
            )
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows, want);
        let located: Vec<(u16, String, String)> = db
            .clickhouse()
            .query("SELECT kind, toString(name), value FROM tags ORDER BY kind")
            .fetch_all()
            .await
            .unwrap();
        let d = |kind: u16, value: &str| (kind, "d".to_owned(), value.to_owned());
        assert_eq!(located, [d(30_001, ""), d(30_003, "a"), d(30_023, "v")]);
    }

    // Property: an id at three levels in one epoch keeps one body row, the richest, whatever the order of the copies,
    // with a row per copy; a body of a stored id keeps the earliest stored `ins` given for it, also after a new
    // body of the same id in the epoch. Source of truth: the rows read by SQL, and data.md#events (one row per id,
    // the richest level, the first insert day).
    #[tokio::test]
    async fn one_row_per_id_at_the_richest_level() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let events = synthetic(3);
        let mut epoch = testkit::epoch(1);
        for (i, level) in [Level::Meta, Level::Full, Level::Lean]
            .into_iter()
            .enumerate()
        {
            epoch.push(copy_at(&events[0], relays[i], level), Seen::New);
        }
        epoch.push(copy_at(&events[1], relays[0], Level::Lean), Seen::New);
        epoch.push_stored(copy_at(&events[1], relays[1], Level::Meta), 20_000);
        epoch.push_stored(copy_at(&events[1], relays[2], Level::Lean), 19_000);
        epoch.push_stored(copy_at(&events[2], relays[0], Level::Full), 19_500);
        epoch.push(copy_at(&events[2], relays[1], Level::Full), Seen::New);
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        let rows: Vec<Body> = db
            .clickhouse()
            .query(&format!("SELECT {BODY} FROM events ORDER BY id"))
            .fetch_all()
            .await
            .unwrap();
        let mut want = vec![
            Body::of(&events[0], "full", SEAL_DAY),
            Body {
                content: String::new(),
                ..Body::of(&events[1], "lean", 19_000)
            },
            Body::of(&events[2], "full", 19_500),
        ];
        want.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(rows, want);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM presence_changes").await,
            8
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 3);
        db.known_by_the_rule().await;
    }

    // Property: relay bytes reach the record as the relay sent them: control characters, NUL, U+2028, the replacement
    // character, quotes and backslashes in content and tags, an empty tag, a tag value of 64 KiB and a content at
    // exactly `max_event_size`; the stored fields give the id again. Bytes that are not UTF-8 never reach an epoch:
    // `admit` refuses them. Source of truth: the event as built by the test, and the id that core computes from the
    // fields read back from ClickHouse.
    #[tokio::test]
    async fn relay_bytes_stored_as_received() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut odd = synthetic(2);
        odd[0].content = "\u{0}\u{1}\t\n\r\u{7f}\u{2028}\u{fffd}\u{1f600} \\\" end".to_owned();
        odd[0].tags = vec![
            vec!["t".to_owned(), "\u{0}x\ny".to_owned()],
            vec![String::new(), String::new()],
            vec!["e".to_owned(), "v".repeat(65_536)],
            Vec::new(),
        ];
        odd[1].content = "\u{10ffff}".repeat(1 << 18);
        let mut epoch = testkit::epoch(1);
        for e in &mut odd {
            e.id = e.computed_id();
            let limit = u32::try_from(e.canonical_size()).unwrap();
            let raw = e.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let r = Received {
                relay,
                method: Method::Req,
                access: bigbrotr_core::Access::Anon,
                raw: raw.into(),
                recv_ms: 9,
                permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
            };
            let digest: [u8; 32] = Sha256::digest(e.sig).into();
            let fingerprint = |_: &bigbrotr_core::EventId| digest[..8].try_into().ok();
            assert!(admit(&r, policy(), limit - 1, fingerprint).is_err());
            epoch.push(admit(&r, policy(), limit, fingerprint).unwrap(), Seen::New);
        }
        let mut raw = odd[0].to_json();
        let at = raw.windows(3).position(|w| w == b"end").unwrap();
        raw[at] = 0xff;
        let len = u64::try_from(raw.len()).unwrap();
        let r = Received {
            relay,
            method: Method::Req,
            access: bigbrotr_core::Access::Anon,
            raw: raw.into(),
            recv_ms: 9,
            permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
        };
        assert!(admit(&r, policy(), 1 << 22, |_| None).is_err());
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        let rows: Vec<Body> = db
            .clickhouse()
            .query(&format!("SELECT {BODY} FROM events FINAL"))
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows.len(), odd.len());
        for e in &odd {
            let want = Body::of(e, "full", SEAL_DAY);
            let b = rows.iter().find(|b| b.id == want.id).unwrap().clone();
            assert_eq!(b, want);
            let stored = Event {
                content: b.content,
                tags: b.tags,
                sig: hex::decode(&b.sig).unwrap().try_into().unwrap(),
                ..e.clone()
            };
            assert_eq!(stored.computed_id(), e.id);
        }
    }

    // Property: `bb_store_epoch_rows_total{table}` counts the rows of acknowledged epochs once, also when the epoch
    // was sent again after a failed transaction, and `bb_store_chain_seconds{lane,step}` observes each step that ran,
    // the failed transaction included. The read of the `Unsure` keys is the step `unsure` (docs/spec/flow.md#epoch,
    // step 1): observed for an epoch with an `Unsure` body, never for one with none, which sends no read. Source of
    // truth: the rows counted by ClickHouse, and the attempts and the `Unsure` copies the test made.
    #[tokio::test]
    async fn metrics_count_acknowledged_rows() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let mut registry = prometheus_client::registry::Registry::default();
        let mut w = db
            .writer()
            .await
            .with_metrics(bigbrotr_store::metrics::register(&mut registry));
        let epoch = walk(1, &synthetic(30), &relays, 1_000);
        refuse(&db, "batch").await;
        assert!(w.commit(&epoch).await.is_err());
        allow(&db, "batch").await;
        w.commit(&epoch).await.unwrap();
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        let value = |series: &str| -> u64 {
            text.lines()
                .find_map(|l| l.strip_prefix(series)?.trim().parse::<u64>().ok())
                .unwrap_or_else(|| panic!("{series}: {text}"))
        };
        for table in [
            "by_arrival",
            "events",
            "presence_changes",
            "id_index",
            "tags",
            "readings",
            "relays",
        ] {
            let rows = ch_count(&db, &format!("SELECT count() FROM {table}")).await;
            assert!(rows > 0, "{table}");
            assert_eq!(
                value(&format!("bb_store_epoch_rows_total{{table=\"{table}\"}}")),
                rows,
                "{table}"
            );
        }
        assert_eq!(
            value("bb_store_chain_seconds_count{lane=\"live\",step=\"postgres\"}"),
            2
        );
        for step in [
            "relays",
            "by_arrival",
            "events",
            "presence_changes",
            "id_index",
            "tags",
            "readings",
        ] {
            assert_eq!(
                value(&format!(
                    "bb_store_chain_seconds_count{{lane=\"live\",step=\"{step}\"}}"
                )),
                1,
                "{step}"
            );
        }
        assert!(!text.contains("step=\"unsure\""), "{text}");

        let mut unsure = testkit::epoch(2);
        unsure.push(copy(&synthetic(31)[30], relays[0], 1_000), Seen::Unsure);
        testkit::seal(&mut unsure, SEAL_MS, W_MS);
        w.commit(&unsure).await.unwrap();
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        let unsure_reads = text
            .lines()
            .find_map(|l| {
                l.strip_prefix("bb_store_chain_seconds_count{lane=\"live\",step=\"unsure\"} ")
            })
            .and_then(|n| n.trim().parse::<u64>().ok());
        assert_eq!(unsure_reads, Some(1), "{text}");
    }

    // Property: `locators_ms` of an acknowledged epoch is the slowest of its locator steps: never above
    // `chain_ms`, for an epoch with rows and one with none; at least the delay of the engine when a locator is slow, also
    // on the retry of a transaction that failed after the ClickHouse steps, which runs no step again and whose
    // `chain_ms` still holds the time of those steps. Source of truth: a ClickHouse whose table settings delay each
    // insert into `tags` by 3 s.
    #[tokio::test]
    async fn ack_locator_time() {
        const DELAY_MS: u32 = 3_000;
        let within = |ack: &Ack| {
            assert!(
                ack.locators_ms <= ack.chain_ms,
                "epoch {}: locators {} ms, chain {} ms",
                ack.epoch,
                ack.locators_ms,
                ack.chain_ms
            );
        };
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        for n in 1..=3 {
            within(
                &w.commit(&walk(n, &synthetic(20), &relays, 0))
                    .await
                    .unwrap(),
            );
        }
        let mut empty = testkit::epoch(4);
        testkit::seal(&mut empty, SEAL_MS, W_MS);
        within(&w.commit(&empty).await.unwrap());

        // A slow ClickHouse: each insert into `tags` waits.
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        for i in 0..2 {
            ch.query(&format!(
                "INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd')"
            ))
            .execute()
            .await
            .unwrap();
        }
        ch.query(
            "ALTER TABLE tags MODIFY SETTING parts_to_delay_insert = 1, parts_to_throw_insert = 1000000, \
             max_delay_to_insert = 3, min_delay_to_insert_ms = 3000",
        )
        .execute()
        .await
        .unwrap();
        let ack = w
            .commit(&walk(5, &synthetic(20), &relays, 5_000))
            .await
            .unwrap();
        within(&ack);
        assert!(ack.locators_ms >= DELAY_MS, "{ack:?}");

        // The transaction fails after the steps; its retry acknowledges the epoch with the time of the first steps.
        let epoch = walk(6, &synthetic(20), &relays, 6_000);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&epoch).await.is_err());
        db.allow_insert_postgres("batch").await;
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(ack.epoch, 6);
        within(&ack);
        assert!(ack.locators_ms >= DELAY_MS, "{ack:?}");
    }
}

mod pg {
    use super::*;

    // Property: the transaction of an epoch is atomic: a backend killed inside it leaves neither the batch row nor
    // a cursor nor the line of an acknowledged epoch, and the next commit of the same epoch, on a new connection,
    // writes both rows and one line.
    // Source of truth: the batch and cursor tables, read by the test.
    #[tokio::test]
    async fn epoch_commit_is_atomic() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        // The test's connection holds a lock that the cursor writes of the transaction wait on, after its batch row.
        db.postgres()
            .batch_execute("BEGIN; LOCK TABLE cursor IN EXCLUSIVE MODE")
            .await
            .unwrap();
        let mut killed = false;
        log::take();
        let result = {
            let commit = w.commit(&epoch);
            tokio::pin!(commit);
            loop {
                tokio::select! {
                    r = &mut commit => break r,
                    pid = waiting(&db), if !killed => {
                        db.postgres().execute("SELECT pg_terminate_backend($1)", &[&pid]).await.unwrap();
                        killed = true;
                    }
                }
            }
        };
        db.postgres().batch_execute("ROLLBACK").await.unwrap();
        assert!(killed && result.is_err(), "{result:?}");
        assert_eq!(log::take_acknowledged(), []);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM cursor").await, 0);
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM cursor").await, 3);
        assert_eq!(log::take_acknowledged(), [ack_line(&db, &ack).await]);
    }

    // Property: an epoch number whose `batch` row another writer committed is never acknowledged, and the
    // transaction that found it moves no cursor; the `batch` row stays the other writer's. Source of truth: the
    // batch and cursor tables, read by the test, and data.md#postgresql (`w`: "all rows of this writer up to w are
    // written").
    #[tokio::test]
    async fn epoch_of_another_writer_is_refused() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        // Both writers open before either commits, so both number their first epoch 1.
        let (mut w1, mut w2) = (db.writer().await, db.writer().await);
        let epoch = |relay, w_ms| {
            let mut e = testkit::epoch(1);
            e.push_cursor(gap(relay, 42));
            testkit::seal(&mut e, SEAL_MS, w_ms);
            e
        };
        let first = epoch(relays[0], 1_000_000);
        let second = epoch(relays[1], 2_000_000);
        assert_eq!(w1.commit(&first).await.unwrap().epoch, 1);
        for _ in 0..2 {
            let e = w2.commit(&second).await.unwrap_err();
            assert!(e.to_string().contains("batch_pkey"), "{e}");
        }
        let batch: Vec<(i64, i64)> = db
            .postgres()
            .query(
                "SELECT epoch, (extract(epoch FROM w) * 1000)::bigint FROM batch",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        assert_eq!(batch, [(1, 1_000_000)]);
        assert_eq!(db.store().cursor(relays[1]).await.unwrap(), None);
        assert_eq!(db.store().cursor(relays[0]).await.unwrap(), Some(42));
    }

    // Property: a transaction that committed but whose answer the writer never read is acknowledged by the retry
    // of its epoch, with no second transaction; the commit stopped between the write and its log line writes no
    // line, and the retry writes one. Source of truth: the batch and cursor tables, read by the test.
    #[tokio::test]
    async fn lost_answer_is_acknowledged() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        // A deferred trigger holds the COMMIT of the transaction on a lock of the test's connection.
        db.postgres()
            .batch_execute(
                "CREATE FUNCTION hold_commit() RETURNS trigger LANGUAGE plpgsql AS \
                 $$BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NULL; END$$; \
                 CREATE CONSTRAINT TRIGGER hold_commit AFTER INSERT ON batch DEFERRABLE INITIALLY DEFERRED \
                 FOR EACH ROW EXECUTE FUNCTION hold_commit(); \
                 SELECT pg_advisory_lock(7)",
            )
            .await
            .unwrap();
        // The writer stops waiting for the answer while COMMIT is sent, as when its 5 s run out; then COMMIT ends.
        log::take();
        tokio::select! {
            r = w.commit(&epoch) => panic!("COMMIT answered while held: {r:?}"),
            _ = waiting(&db) => {}
        }
        db.postgres()
            .batch_execute("SELECT pg_advisory_unlock(7)")
            .await
            .unwrap();
        // The stopped commit sent COMMIT and wrote no line: the line comes only with the answer.
        assert_eq!(log::take_acknowledged(), []);
        // The retry runs on the same connection, after the COMMIT: a second INSERT of epoch 1 would fail.
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(ack.epoch, 1);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM cursor").await, 3);
        assert_eq!(log::take_acknowledged(), [ack_line(&db, &ack).await]);
    }

    // Property: relay_id inserts the host and relay rows once and gives the same id again; a new URL gets a new id.
    // Source of truth: the registry tables.
    #[tokio::test]
    async fn relay_id_is_stable() {
        let db = TempDb::without_fsync().await;
        let url = canonical("wss://relay.example.com/a").unwrap();
        let first = db.store().relay_id(&url, "operator").await.unwrap();
        assert_eq!(db.store().relay_id(&url, "operator").await.unwrap(), first);
        let other = canonical("wss://relay.example.com/b").unwrap();
        assert_ne!(
            db.store().relay_id(&other, "operator").await.unwrap(),
            first
        );
        assert_eq!(pg_count(&db, "SELECT count(*) FROM relay").await, 2);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM host").await, 1);
    }

    // Property: W is the highest `w` of the batch rows of collect: none before the first epoch, never lowered by a
    // later epoch sealed with W 0, and never moved by a row of another writer. Source of truth: the W of each epoch
    // that the test seals, and data.md#postgresql (`w`: "all rows of this writer up to w are written").
    #[tokio::test]
    async fn w_is_the_highest_collect_w() {
        let db = TempDb::without_fsync().await;
        assert_eq!(db.store().w_ms().await.unwrap(), None);
        let mut w = db.writer().await;
        let mut last = None;
        for (number, w_ms) in [(1, W_MS - 60_000), (2, W_MS)] {
            let mut e = testkit::epoch(number);
            testkit::seal(&mut e, SEAL_MS, w_ms);
            last = Some(w.commit(&e).await.unwrap());
        }
        let second = last.unwrap();
        assert_eq!(second.w_ms, W_MS);
        assert_eq!(db.store().w_ms().await.unwrap(), Some(second.w_ms));
        let mut restart = testkit::epoch(3);
        testkit::seal(&mut restart, SEAL_MS, 0);
        w.commit(&restart).await.unwrap();
        db.postgres()
            .execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES (4, 'import:1', timestamptz 'epoch' + $1::bigint * interval '1 millisecond', 0, 0, 0)",
                &[&(W_MS + 60_000)],
            )
            .await
            .unwrap();
        assert_eq!(db.store().w_ms().await.unwrap(), Some(second.w_ms));
    }
}

// Property: a chain whose writer has provenance `off` writes the body of each event once and no copy; every copy after
// the first of its id is counted in `Ack::copies`, never written, and the readings are written as ever. Source of truth:
// 1,000 events, each served by 3 relays.
#[tokio::test]
async fn provenance_off_writes_no_copies() {
    let db = TempDb::without_fsync().await;
    let served = relays(&db, 3).await;
    let events = synthetic(1_000);
    // A clock that the test does not move: every row goes into the epoch that the close of the channel seals.
    let writer = db
        .writer()
        .await
        .with_provenance(bigbrotr_core::doc::Provenance::Off)
        .with_inputs(bigbrotr_store::chain::Inputs {
            clock: std::sync::Arc::new(testkit::Manual::new(SEAL_MS)),
            ..bigbrotr_store::chain::Inputs::default()
        });
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, writer, acks));
    let mut map = bigbrotr_store::dedupe::Recent::default();
    for (i, e) in events.iter().enumerate() {
        for (k, &r) in served.iter().enumerate() {
            let a = copy(e, r, 1_796_860_000_000 + i64::try_from(i * 3 + k).unwrap());
            let seen = map.enter(&a, 1);
            tx.send(bigbrotr_store::chain::Item::Copy(a, seen, permit()))
                .await
                .unwrap();
        }
    }
    for &r in &served {
        let rows = Box::new(read(r, around(&events), 0));
        tx.send(Item::Reading(rows, Change::Keep)).await.unwrap();
    }
    drop(tx);
    chain.await.unwrap().unwrap();
    let last: Ack = ack.borrow().unwrap();
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    assert_eq!(
        last.epoch,
        u64::try_from(SEAL_MS).unwrap(),
        "the seal time: {last:?}"
    );
    assert_eq!(last.copies, 2_000);
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 1_000);
    assert_eq!(
        ch_count(&db, "SELECT uniqExact(id) FROM events").await,
        1_000
    );
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes").await,
        0
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM readings").await, 3);
    assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);

    // The same events with provenance `all`: 3 copies each, and none only counted.
    let db = TempDb::without_fsync().await;
    let ids = relays(&db, 3).await;
    let ack = db
        .writer()
        .await
        .commit(&walk(1, &events[..10], &ids, 1_000))
        .await
        .unwrap();
    assert_eq!(ack.copies, 0);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes").await,
        30
    );
}

// Property: with provenance `off` no row of a single relay is written: an epoch that holds one is refused before any
// step, also when it is sent again, and a chain that gets one ends, so collect stops; no row of the epoch is in either
// engine, and the writer goes on with a good epoch. Source of truth: the rows read by SQL.
#[tokio::test]
async fn a_copy_with_provenance_off_is_refused() {
    let db = TempDb::without_fsync().await;
    let served = relays(&db, 2).await;
    let events = synthetic(2);
    let (e, window) = (&events[0], around(&events[..1]));
    let nothing = async || {
        for table in [
            "by_arrival",
            "events",
            "presence_changes",
            "readings",
            "relays",
        ] {
            let rows = ch_count(&db, &format!("SELECT count() FROM {table}")).await;
            assert_eq!(rows, 0, "{table}");
        }
        for table in ["batch", "epoch_journal"] {
            let rows = pg_count(&db, &format!("SELECT count(*) FROM {table}")).await;
            assert_eq!(rows, 0, "{table}");
        }
    };
    let is_refused = |e: &bigbrotr_store::Error| {
        assert!(
            matches!(e, bigbrotr_store::Error::ProvenanceOffRow { rows: 1 }),
            "{e}"
        );
        assert_eq!(e.exit_code(), 1);
    };
    // A copy that came while the epoch was `all`, then the epoch turned `off`: the row that a bug would push.
    let mut bad = walk(1, &events[..1], &served[..1], 0);
    testkit::provenance_off(&mut bad);
    let mut w = db.writer().await;
    for _ in 0..2 {
        is_refused(&w.commit(&bad).await.unwrap_err());
    }
    nothing().await;

    let mut map = bigbrotr_store::dedupe::Recent::default();
    map.enter(&copy(e, served[0], STARTED_MS), 1);
    let gone = change(e, served[0], 1, 0);
    let items = [
        Item::Announced {
            id: map.known_id(&e.id).unwrap(),
            relay: served[1],
            access: Access::Anon,
            recv_ms: STARTED_MS,
        },
        Item::Reading(
            Box::new(ReadingRows::new(&reading(served[0], window, 0), &[gone]).unwrap()),
            Change::Keep,
        ),
    ];
    for item in items {
        let writer = db
            .writer()
            .await
            .with_provenance(bigbrotr_core::doc::Provenance::Off)
            .with_inputs(bigbrotr_store::chain::Inputs {
                clock: Arc::new(testkit::Manual::new(SEAL_MS)),
                ..bigbrotr_store::chain::Inputs::default()
            });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, writer, acks));
        let body = Item::Copy(copy(e, served[0], STARTED_MS), Seen::New, permit());
        for item in [body, item] {
            tx.send(item).await.unwrap();
        }
        is_refused(&chain.await.unwrap().unwrap_err());
        assert!(ack.borrow().is_none());
        nothing().await;
    }

    let ack = w
        .commit(&walk_off(1, &events, &served[..1], 0))
        .await
        .unwrap();
    assert_eq!((ack.epoch, ack.copies), (1, 0));
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 2);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM presence_changes").await,
        0
    );
}
