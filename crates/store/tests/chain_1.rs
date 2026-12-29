//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::{HashMap, HashSet};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId,
};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::{Key, resolve};
use bigbrotr_store::testkit::{self, INSERT_INTO, TempDb};
use bigbrotr_store::writer::{Ack, Change, Retention, SessionMethod, SessionRow, Stream};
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
        let epoch = walk(n, events, &relays, n * 1_000);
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
// of events, which makes one part for each month partition, then sightings and the four locators, then sessions; each
// starts after the one before finished. What a view writes belongs to the insert of its table: `collect_span` is in the
// insert of sessions and has none of its own. Source of truth: the query log of ClickHouse (start and end of every
// INSERT of the user collect in this database) and its part log (the partition and rows of the parts of each INSERT, as
// the DDL partitions them).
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
    // hosts, relays, by_arrival, events, sightings, the four locators, sessions (`TempDb::query_log`).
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
    let parallel = span(&["sightings", "id_index", "tags", "by_time", "by_author"]);
    let sessions_step = span(&["sessions"]);
    assert!(hosts_step.1 <= relays_step.0, "{log:?}");
    assert!(relays_step.1 <= bodies.0, "{log:?}");
    assert!(bodies.1 <= parallel.0, "{log:?}");
    assert!(parallel.1 <= sessions_step.0, "{log:?}");
    assert_eq!(log.len(), 10, "one insert per table: {log:?}");
}

// Property: the same epoch committed twice leaves the record of one commit: equal FINAL counts and rows, and no
// sighting key twice. Source of truth: the dump after one commit, and the keys of sightings counted by ClickHouse.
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
        ch_count(&db, "SELECT count() FROM sightings FINAL").await,
        150 * 4
    );
    assert_eq!(
        ch_count(
            &db,
            "SELECT count() FROM (SELECT created_at, id, relay, method, src FROM sightings FINAL \
             GROUP BY ALL HAVING count() > 1)"
        )
        .await,
        0
    );
    // The two commits wrote every sighting key twice; the merge keeps one row per key.
    assert_eq!(
        ch_count(&db, "SELECT count() FROM sightings").await,
        2 * 150 * 4
    );
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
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
    for step in ["sessions", "batch"] {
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

// Property: `run` commits every item it was sent (copies, an announced id, a session row with a change of its cursor),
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
    tx.send(bigbrotr_store::chain::Item::Session(
        session(7_000, relays[1], 1, 2, Status::Ok),
        Stream::Live,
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
        ch_count(&db, "SELECT count() FROM sightings FINAL").await,
        91
    );
    assert_eq!(
        ch_count(
            &db,
            &format!(
                "SELECT count() FROM sightings FINAL WHERE method = 'neg' AND relay = {}",
                relays[1].0
            )
        )
        .await,
        1
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM sessions FINAL").await, 1);
    assert_eq!(db.store().cursor(relays[1]).await.unwrap(), Some(42));
    assert_eq!(sightings_without_event(&db).await, 0);
}

// Property: `close_open_sessions` gives every open session a final `interrupted` row at W, the highest `w` of the
// batch rows of collect, and leaves closed sessions alone; a `req` session then covers nothing. Source of truth: the
// sessions FINAL rows read by the test, and the W the test sealed the epoch with.
#[tokio::test]
async fn open_sessions_close_at_w() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let mut epoch = testkit::epoch(1);
    epoch.push_session(session(1, relays[0], 100, 200, Status::Open));
    epoch.push_session(session(2, relays[1], 100, 200, Status::Ok));
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    let mut w = db.writer().await;
    w.commit(&epoch).await.unwrap();
    assert_eq!(w.close_open_sessions().await.unwrap(), 1);
    let rows: Vec<(u64, String, u64, u64, i64)> = db
        .clickhouse()
        .query("SELECT id, toString(status), t_from, t_to, toUnixTimestamp64Milli(ended) FROM sessions FINAL ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            (1, "interrupted".to_owned(), 200, 200, W_MS),
            (2, "ok".to_owned(), 100, 200, 1_796_860_700_000),
        ]
    );
    assert_eq!(w.close_open_sessions().await.unwrap(), 0);
}

// Property: the last row of a session that began in the last millisecond of a month and ended in the next one replaces
// its open row, whoever writes it: collect at the end of the session, or the start after a crash. Source of truth: the
// month of `started` in the key (docs/spec/data.md#sessions-key), and the rows that stay when all parts are merged.
#[tokio::test]
async fn a_session_over_the_end_of_a_month() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    // 2026-11-30 23:59:59.999 UTC
    let started_ms = 1_796_083_199_999;
    let of = |id: u64, status: Status| {
        let mut row = session(
            id,
            relays[usize::try_from(id).unwrap() - 1],
            100,
            200,
            status,
        );
        row.started_ms = started_ms;
        row
    };
    let mut w = db.writer().await;
    for (number, rows) in [
        (1, vec![of(1, Status::Open), of(2, Status::Open)]),
        (2, vec![of(1, Status::Ok)]),
    ] {
        let mut epoch = testkit::epoch(number);
        for row in rows {
            epoch.push_session(row);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        w.commit(&epoch).await.unwrap();
    }
    assert_eq!(w.close_open_sessions().await.unwrap(), 1);
    let ch = db.clickhouse();
    ch.query("OPTIMIZE TABLE sessions FINAL")
        .execute()
        .await
        .unwrap();
    let rows: Vec<(u64, String, i64, bool)> = ch
        .query(
            "SELECT id, toString(status), toUnixTimestamp64Milli(started), toYYYYMM(ended, 'UTC') = 202612 \
             FROM sessions ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            (1, "ok".to_owned(), started_ms, true),
            (2, "interrupted".to_owned(), started_ms, true),
        ]
    );
}

// Property: `open_sessions` counts the sessions whose final row is `open`, as the user `collect`, and writes nothing:
// a session with a later closed row is not counted, and the rows of both engines are the same before and after.
// Source of truth: the session rows the test committed, and raw counts read with SQL written here.
#[tokio::test]
async fn open_sessions_count_without_a_write() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let w = db.store_as("collect").await.writer().await.unwrap();
    assert_eq!(w.open_sessions().await.unwrap(), 0);
    let mut epoch = testkit::epoch(1);
    epoch.push_session(session(1, relays[0], 100, 200, Status::Open));
    epoch.push_session(session(2, relays[1], 100, 200, Status::Ok));
    epoch.push_session(session(3, relays[1], 100, 200, Status::Open));
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
    // The final row of session 3, in a later epoch, as the actor writes it.
    let mut epoch = testkit::epoch(2);
    epoch.push_session(session(3, relays[1], 100, 200, Status::Interrupted));
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
    let rows = || async {
        (
            ch_count(&db, "SELECT count() FROM sessions").await,
            pg_count(&db, "SELECT count(*) FROM batch").await,
            pg_count(&db, "SELECT count(*) FROM marked_day").await,
        )
    };
    let before = rows().await;
    assert_eq!(before, (4, 2, 0));
    assert_eq!(w.open_sessions().await.unwrap(), 1);
    assert_eq!(w.open_sessions().await.unwrap(), 1);
    assert_eq!(rows().await, before);
}

// Property: the final row of a session has the insert day of the epoch that wrote it, and so have the transitions and the
// horizon that the session found: one that ended before midnight is of the next day when its epoch is sealed after it. A
// session that a start closes is of the day of the start, though its end is W. Source of truth: the times of the seals here,
// the clock of ClickHouse; docs/spec/data.md#session-day.
#[tokio::test]
async fn a_final_row_has_its_insert_day() {
    use bigbrotr_core::doc::TransitionState::Gone;

    // 100 ms before the midnight that ends it.
    const DAY: u64 = 20_796;
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(1);
    let mut w = db.writer().await;
    let days = "SELECT toUInt64(ins) FROM sessions FINAL WHERE id = 1";

    let mut epoch = testkit::epoch(1);
    epoch.push_session(session(1, relay, 100, 200, Status::Open));
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    w.commit(&epoch).await.unwrap();
    assert_eq!(ch_count(&db, days).await, DAY);

    let mut epoch = testkit::epoch(2);
    epoch.push_session(session(1, relay, 100, 200, Status::Ok));
    epoch.push_transition(transition(&events[0], relay, 1, ENDED_MS, Gone));
    epoch.push_retention(retention(relay, 1, (100, 200), 3));
    epoch.push_session(session(2, relay, 100, 200, Status::Open));
    testkit::seal(&mut epoch, SEAL_MS + 200_000, W_MS);
    w.commit(&epoch).await.unwrap();
    assert_eq!(ch_count(&db, days).await, DAY + 1);
    for table in ["transitions", "retention"] {
        let of = format!("SELECT toUInt64(ins) FROM {table}");
        assert_eq!(ch_count(&db, &of).await, DAY + 1, "{table}");
    }

    let today = "SELECT toUInt64(toUInt16(toDate(now('UTC'))))";
    let first = ch_count(&db, today).await;
    assert_eq!(w.close_open_sessions().await.unwrap(), 1);
    let last = ch_count(&db, today).await;
    let closed = ch_count(&db, "SELECT toUInt64(ins) FROM sessions FINAL WHERE id = 2").await;
    assert!((first..=last).contains(&closed), "{closed}");
}

/// The marks of `marked_day`: table, insert day, `since` in Unix milliseconds.
async fn marks(db: &TempDb) -> Vec<(String, i32, i64)> {
    db.postgres()
        .query(
            "SELECT tbl, ins, (extract(epoch FROM since) * 1000)::bigint FROM marked_day ORDER BY tbl, ins",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

// Property: `mark_days` marks each UTC insert day of `[from, to)` for each given locator in one transaction, through
// the store of the user `collect`: a day already marked keeps its first `since`, the end of the range is open, an
// empty range or no locator writes nothing, a day beyond the `UInt16` days of `ins` is the last one (the day the
// writer gives a row sealed then), a refused row rolls back every mark of the call, and two calls at once on the same
// days leave one row per day and locator. Source of truth: docs/spec/data.md#postgresql (`marked_day`, key `(tbl,
// ins)`), and the UTC days computed here from the ranges.
#[tokio::test]
async fn mark_days_marks_each_day_once() {
    use bigbrotr_store::pg::rows::marked_day::Locator;
    use std::time::{Duration, UNIX_EPOCH};
    const DAY: i64 = 86_400_000;
    let at = |ms: i64| UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap());
    let d = i32::from(SEAL_DAY);
    let t0 = i64::from(d) * DAY;
    let (since_1, since_2) = (t0 + 1_000, t0 + 2_000);
    let db = TempDb::without_fsync().await;
    let mut w = db.store_as("collect").await.writer().await.unwrap();

    // Two days of two locators, given out of order and once twice.
    let both = [Locator::Tags, Locator::IdIndex, Locator::Tags];
    assert_eq!(
        w.mark_days(&both, t0 + DAY / 2, t0 + DAY + DAY / 2, at(since_1))
            .await
            .unwrap(),
        4
    );
    // Days d + 1 and d + 2 of three locators: d + 1 keeps its first `since` for the two it had.
    let three = [Locator::IdIndex, Locator::Tags, Locator::ByTime];
    assert_eq!(
        w.mark_days(&three, t0 + DAY + 1, t0 + 3 * DAY, at(since_2))
            .await
            .unwrap(),
        4
    );
    // The last millisecond of day d + 2 is in it; the range ends before day d + 3.
    assert_eq!(
        w.mark_days(
            &[Locator::ByAuthor],
            t0 + 3 * DAY - 1,
            t0 + 3 * DAY,
            at(since_2)
        )
        .await
        .unwrap(),
        1
    );
    for (from, to, tables) in [
        (t0, t0, &both[..]),
        (t0 + DAY, t0, &both[..]),
        (t0, t0 + 5 * DAY, &[][..]),
    ] {
        assert_eq!(w.mark_days(tables, from, to, at(since_2)).await.unwrap(), 0);
    }
    let s = |t: &str, day: i32, since: i64| (t.to_owned(), day, since);
    assert_eq!(
        marks(&db).await,
        [
            s("by_author", d + 2, since_2),
            s("by_time", d + 1, since_2),
            s("by_time", d + 2, since_2),
            s("id_index", d, since_1),
            s("id_index", d + 1, since_1),
            s("id_index", d + 2, since_2),
            s("tags", d, since_1),
            s("tags", d + 1, since_1),
            s("tags", d + 2, since_2),
        ]
    );

    // A clock past 2149: the day of `ins` is the last of UInt16, as the writer seals a row then.
    let far = 7_000_000_000_000;
    assert_eq!(
        w.mark_days(&[Locator::ByAuthor], far, far + DAY, at(since_2))
            .await
            .unwrap(),
        1
    );
    assert!(marks(&db).await.contains(&s("by_author", 65_535, since_2)));

    // The row of `tags` on day d + 6 is refused: no mark of the call stays, and the next call works.
    db.postgres()
        .batch_execute(&format!(
            "CREATE FUNCTION refuse_mark() RETURNS trigger LANGUAGE plpgsql AS \
             $$BEGIN IF NEW.tbl = 'tags' AND NEW.ins = {} THEN RAISE EXCEPTION 'refused by the test'; END IF; \
             RETURN NEW; END$$; \
             CREATE TRIGGER refuse_mark BEFORE INSERT ON marked_day FOR EACH ROW EXECUTE FUNCTION refuse_mark()",
            d + 6
        ))
        .await
        .unwrap();
    let before = marks(&db).await;
    assert!(
        w.mark_days(&both, t0 + 5 * DAY, t0 + 7 * DAY, at(since_2))
            .await
            .is_err()
    );
    assert_eq!(marks(&db).await, before);
    db.postgres()
        .batch_execute("DROP TRIGGER refuse_mark ON marked_day")
        .await
        .unwrap();
    assert_eq!(
        w.mark_days(&both, t0 + 5 * DAY, t0 + 7 * DAY, at(since_2))
            .await
            .unwrap(),
        4
    );

    // Two writers at once on the same four marks: each mark is added once.
    let mut other = db.store_as("collect").await.writer().await.unwrap();
    let (a, b) = tokio::join!(
        w.mark_days(&both, t0 + 10 * DAY, t0 + 12 * DAY, at(since_1)),
        other.mark_days(&both, t0 + 10 * DAY, t0 + 12 * DAY, at(since_2)),
    );
    assert_eq!(a.unwrap() + b.unwrap(), 4);
    let late: Vec<_> = marks(&db)
        .await
        .into_iter()
        .filter(|m| m.1 >= d + 10 && m.1 < d + 12)
        .collect();
    assert_eq!(late.len(), 4);
}

// Property: W is the watermark of the producer, never the time of the seal: each epoch takes the highest
// `Item::Watermark` received before its seal, 0 before any, and an open live session closes at that W, so its window
// never claims a copy received after it. Source of truth: the watermarks the test sends, and docs/spec/collect.md
// (W: "the receive time up to which every live row of every relay is in a confirmed epoch").
#[tokio::test]
async fn run_takes_w_from_the_producer() {
    use bigbrotr_store::chain::Item;
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(2);
    let live = SessionRow {
        method: SessionMethod::Live,
        started_ms: START,
        ..session(1, relay, 0, 0, Status::Open)
    };
    let runs = [
        // No watermark yet: W is 0.
        (
            vec![
                Item::Session(live, Stream::Live, Change::Keep),
                Item::Copy(copy(&events[0], relay, START + 100), Seen::New, permit()),
            ],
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
    assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
    let ended: Vec<(String, i64)> = db
        .clickhouse()
        .query("SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(ended, [("interrupted".to_owned(), START + 200)]);
}

// Property: live copies that the admission stage still holds when an epoch is sealed never fall under its W, even
// though the actors received them before the seal: the sealed epoch's W is at most the oldest receive time still
// queued. After a crash that loses them, `close_open_sessions` closes the live session at that W, so no live window
// covers a copy without its sighting. Source of truth: the receive times the test sends, and docs/spec/collect.md
// (W: "the receive time up to which every live row of every relay is in a confirmed epoch"; Crash: "open sessions
// close at W").
#[tokio::test]
async fn w_never_ahead_of_queued_rows() {
    use bigbrotr_store::chain::Item;
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(3);
    let live = |e: &Event, recv_ms| {
        let raw = e.to_json();
        let len = u64::try_from(raw.len()).unwrap();
        let r = Received {
            relay,
            session: SessionId(1),
            method: Method::Live,
            access: bigbrotr_core::Access::Anon,
            raw: raw.into(),
            recv_ms,
            permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
        };
        admit(&r, policy(), 1 << 20, |_| None).unwrap()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, mut ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
    tx.send(Item::Session(
        SessionRow {
            method: SessionMethod::Live,
            started_ms: START,
            ..session(1, relay, 0, 0, Status::Open)
        },
        Stream::Live,
        Change::Keep,
    ))
    .await
    .unwrap();
    tx.send(Item::Copy(
        live(&events[0], START + 100),
        Seen::New,
        permit(),
    ))
    .await
    .unwrap();
    tx.send(Item::Watermark(START + 150)).await.unwrap();
    // Received before the seal, which is the wall clock, long after START; held in the queue until the epoch is
    // acknowledged.
    let queued = [START + 200, START + 300];
    ack.changed().await.unwrap();
    let sealed_w = ack.borrow().unwrap().w_ms;
    assert_eq!(sealed_w, START + 150);
    assert!(queued.iter().all(|&recv| sealed_w <= recv));
    for (e, &recv) in events[1..].iter().zip(&queued) {
        tx.send(Item::Copy(live(e, recv), Seen::New, permit()))
            .await
            .unwrap();
    }
    // The crash: the open epoch with the queued copies is lost.
    chain.abort();
    let _ = chain.await;
    drop(tx);

    assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
    let (started, ended): (i64, i64) = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE method = 'live'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((started, ended), (START, sealed_w));
    let seen: HashSet<i64> = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(first_seen) FROM sightings WHERE method = 'live'")
        .fetch_all::<i64>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    for recv in [START + 100].iter().chain(&queued) {
        let covered = (started..ended).contains(recv);
        assert!(
            !covered || seen.contains(recv),
            "copy at {recv} in [{started}, {ended}) has no sighting"
        );
    }
    assert!(seen.contains(&(START + 100)));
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

// Property: a final session row in an epoch whose `sessions` step fails is not acknowledged: no `batch` row, the
// cursor stays where the last acknowledged epoch put it, and the open row stands. The retry of the same epoch
// writes exactly one final row, also when the failure is the PostgreSQL transaction after the `sessions` step and
// when ClickHouse merged the parts in between. doctor finds every invariant at 0 after the failed `sessions` step and
// after each acknowledged epoch. Source of truth: the `sessions` rows and the cursor read by SQL, and the invariants
// of `bigbrotr doctor` (lane store-ops).
#[tokio::test]
async fn session_gap_on_failed_epoch() {
    for step in ["sessions", "batch"] {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = synthetic(40);
        let t_from = events.iter().map(|e| e.created_at).min().unwrap();
        let t_to = events.iter().map(|e| e.created_at).max().unwrap() + 1;
        let mut w = db.writer().await;
        // Epoch 1: an earlier session above the window with its cursor, and the open row of session 2.
        let mut first = testkit::epoch(1);
        first.push_session(SessionRow {
            ended_ms: W_MS - 1_000,
            ..session(1, relay, t_to, t_to + 100, Status::Ok)
        });
        first.push_cursor(gap(relay, i64::try_from(t_to).unwrap()));
        first.push_session(session(2, relay, t_from, t_to, Status::Open));
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();
        assert_eq!(broken(&db).await, [], "{step}");

        // Epoch 2: the copies of the window, the final row of session 2 and its cursor move, with W after its end.
        let mut second = testkit::epoch(2);
        for e in &events {
            second.push(copy(e, relay, 1_796_860_000_000), Seen::New);
        }
        second.push_session(session(2, relay, t_from, t_to, Status::Ok));
        second.push_cursor(gap(relay, i64::try_from(t_from).unwrap()));
        testkit::seal(&mut second, SEAL_MS, SEAL_MS);
        refuse(&db, step).await;
        assert!(w.commit(&second).await.is_err(), "{step}");
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM batch WHERE epoch = 2").await,
            0,
            "{step}"
        );
        assert_eq!(
            db.store().cursor(relay).await.unwrap(),
            Some(i64::try_from(t_to).unwrap()),
            "{step}"
        );
        if step == "sessions" {
            let open: Vec<String> = db
                .clickhouse()
                .query("SELECT toString(status) FROM sessions FINAL WHERE id = 2")
                .fetch_all()
                .await
                .unwrap();
            assert_eq!(open, ["open"]);
            assert_eq!(broken(&db).await, []);
        }
        for table in ["events", "sightings", "sessions"] {
            db.clickhouse()
                .query(&format!("OPTIMIZE TABLE {table} FINAL"))
                .execute()
                .await
                .unwrap();
        }
        allow(&db, step).await;
        assert_eq!(w.commit(&second).await.unwrap().epoch, 2, "{step}");
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM sessions WHERE id = 2 AND status != 'open'"
            )
            .await,
            1,
            "{step}"
        );
        let last: (String, u64, u64) = db
            .clickhouse()
            .query("SELECT toString(status), t_from, t_to FROM sessions FINAL WHERE id = 2")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(last, ("ok".to_owned(), t_from, t_to), "{step}");
        assert_eq!(
            db.store().cursor(relay).await.unwrap(),
            Some(i64::try_from(t_from).unwrap()),
            "{step}"
        );
        assert_eq!(broken(&db).await, [], "{step}");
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
        // Each copy has its sighting, on the day of its epoch.
        let sightings: Vec<(u32, u16)> = db
            .clickhouse()
            .query("SELECT relay, ins FROM sightings FINAL ORDER BY relay")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            sightings,
            [(relays[0].0, SEAL_DAY), (relays[1].0, SEAL_DAY + 3)]
        );
    }
}

/// The event `n` of the copies of `newest_id`: `base` at `created_at`, with its own content and the id of it.
fn at_time(base: &Event, created_at: u64, n: usize) -> Event {
    of_kind(base, created_at, n, base.kind.0)
}

/// `at_time` of kind `kind`.
fn of_kind(base: &Event, created_at: u64, n: usize, kind: u16) -> Event {
    let mut e = base.clone();
    e.kind = Kind(kind);
    e.created_at = created_at;
    e.content = format!("newest {n}");
    e.id = e.computed_id();
    e
}

/// The restricted kinds, as docs/spec/collect.md#restricted lists them.
const RESTRICTED_KINDS: [u16; 4] = [4, 78, 1059, 30078];

/// The answer of `Store::newest_id` by its definition, a fold over the copies that the writer stored: the largest
/// (`created_at`, id) of `relay` at or below `until` of a kind outside the restricted set.
fn newest_of(stored: &[(Event, RelayId)], relay: RelayId, until: u64) -> Option<EventId> {
    stored
        .iter()
        .filter(|(e, r)| {
            *r == relay && e.created_at <= until && !RESTRICTED_KINDS.contains(&e.kind.0)
        })
        .map(|(e, _)| (e.created_at, e.id))
        .max()
        .map(|(_, id)| id)
}

/// Writes `copies` in one epoch of the writer; each is a copy that its relay served at its index.
async fn store_copies(db: &TempDb, number: u64, copies: &[(Event, RelayId)]) {
    let mut epoch = testkit::epoch(number);
    for (i, (e, r)) in copies.iter().enumerate() {
        let recv = 1_796_860_000_000 + i64::try_from(i).unwrap();
        epoch.push(known_copy(e, *r, recv), Seen::New);
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
}

/// A sighting of `id` by `relay` from the import `src`, as an import writes it (docs/spec/data.md#import).
async fn imported(db: &TempDb, created_at: u64, id: EventId, relay: RelayId, src: u16) {
    sighted(db, created_at, id, relay, ("import", src)).await;
}

async fn sighted(
    db: &TempDb,
    created_at: u64,
    id: EventId,
    relay: RelayId,
    (method, src): (&str, u16),
) {
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ?, unhex(?), ?, ?, ?, now64(3), 20796, 1",
        )
        .bind(created_at)
        .bind(hex::encode(id.0))
        .bind(relay.0)
        .bind(method)
        .bind(src)
        .execute()
        .await
        .unwrap();
}

// Property: `Store::newest_id(relay, until)` is the id of the newest sighting of `relay` with `src = 0` at or below
// `until` of a kind outside the restricted set, the largest id on a tie of `created_at`, for every `until` at and
// around each stored time: across both overflow partitions and several months, for a relay with none (`None`), one
// with only imported sightings and own sightings of restricted kinds (`None`), one whose newer sightings are above
// `until` (the answer goes back), and with a newer imported sighting (`src` 1), a newer own sighting of each
// restricted kind, a newer one behind AUTH and a newer sighting of another relay beside it, which are never the answer.
// The stores of the roles `collect` and `census`, with their real grants, read the same answer. Source of truth: a fold
// over the copies the test gave the writer (`newest_of`), docs/spec/collect.md#class, step 4 ("the newest known id of
// that relay"), and docs/spec/collect.md#restricted, rule 1 (no spot check samples them, "not in the probe").
#[tokio::test]
async fn newest_id_is_the_newest_own_sighting() {
    let db = TempDb::without_fsync().await;
    let r = relays(&db, 3).await;
    let (a, b, none) = (r[0], r[1], r[2]);
    let base = synthetic(1).remove(0);
    const T1: u64 = 1_700_000_000;
    const T2: u64 = 1_750_000_000;
    // (relay, created_at, kind): every kind but the restricted ones is allowed, one with versions too; a's and `none`'s
    // rows of the restricted kinds are newer than each allowed row near them.
    let times = [
        (a, 1_500_000_000, 1),
        (a, T1, 1),
        (a, T1, 1),
        (a, T1, 1),
        (a, T1 + 1, 4),
        (a, T2, 1),
        (a, T2 + 1, 4),
        (a, T2 + 2, 78),
        (a, T2 + 3, 1059),
        (a, T2 + 4, 30078),
        (a, 2_300_000_000, 30_023),
        (a, 2_300_000_100, 1059),
        (b, T2 + 10, 0),
        (b, T1 - 10, 10_002),
        (none, T2 + 20, 1059),
        (none, T1, 4),
    ];
    let stored: Vec<(Event, RelayId)> = times
        .iter()
        .enumerate()
        .map(|(n, &(relay, t, kind))| (of_kind(&base, t, n, kind), relay))
        .collect();
    // Two epochs: the answer is read across parts.
    store_copies(&db, 1, &stored[..4]).await;
    store_copies(&db, 2, &stored[4..]).await;
    // Newer than T2 of a: an imported sighting of a, of the same and of another id; none for the relay `none`.
    imported(&db, T2 + 5, at_time(&base, T2 + 5, 100).id, a, 1).await;
    imported(&db, T2 + 6, stored[5].0.id, a, 1).await;
    imported(&db, T2 + 7, at_time(&base, T2 + 7, 101).id, none, 1).await;
    // Newer too, and given only behind AUTH.
    for (relay, method) in [(a, "live_auth"), (none, "req_auth"), (none, "neg_auth")] {
        let id = at_time(&base, T2 + 8, 102).id;
        sighted(&db, T2 + 8, id, relay, (method, 0)).await;
    }

    let collect = db.store_as("collect").await;
    let census = db.store_as("census").await;
    let mut untils = vec![0, u64::MAX];
    for &(_, t, _) in &times {
        untils.extend([t - 1, t, t + 1]);
    }
    untils.extend([T2 + 5, T2 + 6, T2 + 7, T2 + 8]);
    for relay in [a, b, none] {
        for &until in &untils {
            let want = newest_of(&stored, relay, until);
            for store in [db.store(), &collect, &census] {
                assert_eq!(
                    store.newest_id(relay, until).await.unwrap(),
                    want,
                    "relay {relay:?} until {until}"
                );
            }
        }
    }
    // The tie at T1 gives the largest of its three ids, below a newer kind 4 row; above the rows of the four
    // restricted kinds, a's kind 1 row at T2; the newest row of a, of kind 1059, is passed for the kind 30023 row below it;
    // the relay with only imported sightings and restricted kinds has none.
    let tie = stored[1..4].iter().map(|(e, _)| e.id).max();
    assert_eq!(db.store().newest_id(a, T2 - 1).await.unwrap(), tie);
    assert_eq!(
        db.store().newest_id(a, T2 + 4).await.unwrap(),
        Some(stored[5].0.id)
    );
    assert_eq!(
        db.store().newest_id(a, u64::MAX).await.unwrap(),
        Some(stored[10].0.id)
    );
    assert_eq!(db.store().newest_id(none, u64::MAX).await.unwrap(), None);
}

// Property: for a relay with a large history, the read takes the newest sighting from the end of the key order and
// stops there: it reads a few granules, also when the sightings of another relay with newer times lie above it,
// which the skip index of the relays passes unread; the answer is the fold of the copies. Source of truth: `read_rows`
// of the query in `system.query_log`, for backwards the engine reads 1, 2, 4 granules of 2,048 rows and so on, and the
// fold `newest_of`.
#[tokio::test]
async fn newest_id_reads_backwards() {
    const N: usize = 40_000;
    let db = TempDb::without_fsync().await;
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);
    let base = synthetic(1).remove(0);
    let start: u64 = 1_700_000_000;
    let stored: Vec<(Event, RelayId)> = (0..2 * N)
        .map(|n| {
            // a: the first N seconds; b: the N seconds after them.
            let relay = if n < N { a } else { b };
            (at_time(&base, start + u64::try_from(n).unwrap(), n), relay)
        })
        .collect();
    store_copies(&db, 1, &stored).await;
    for (relay, until) in [(a, u64::MAX), (b, u64::MAX), (b, start + 100)] {
        assert_eq!(
            db.store().newest_id(relay, until).await.unwrap(),
            newest_of(&stored, relay, until),
            "relay {relay:?} until {until}"
        );
    }
    let read: Vec<u64> = db
        .query_log(
            "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query LIKE 'SELECT id FROM sightings WHERE created_at <= % LIMIT 1%' ORDER BY event_time_microseconds",
            3,
        )
        .await;
    assert_eq!(read.len(), 3, "{read:?}");
    // a: its newest lies below the N rows of b, and one granule can hold rows of both. b: its newest is the last row.
    // b below `start + 100`: it has none there.
    assert!(read.iter().all(|rows| *rows <= 7 * 2_048), "{read:?}");
}

mod writer {
    use super::*;

    // Property: a transition or a horizon goes only into the epoch that holds the `ok` final row of its session on its
    // relay. With another final status, the open row alone, no row, or the row of another relay, the commit refuses the
    // epoch: no row in either engine, and nothing acknowledged, also when it is sent again. With the `ok` row, both
    // tables and `sessions.compared` land with it, every horizon of the session. A chain that gets a transition of
    // another relay than its session's ends with that error. Source of truth: docs/spec/data.md#transitions and the
    // rows read by SQL against the values sent.
    #[tokio::test]
    async fn transitions_need_ok_final_row() {
        use bigbrotr_core::doc::TransitionState::{Back, Gone};
        use bigbrotr_store::Error;

        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(2);
        let r = relays[0];
        let mut w = db.writer().await;
        let epoch = |last: Option<(RelayId, Status)>| {
            let mut e = testkit::epoch(1);
            e.push(copy(&events[0], r, 1_796_860_000_000), Seen::New);
            if let Some((relay, status)) = last {
                e.push_session(SessionRow {
                    compared: 12_345,
                    ..session(7, relay, 0, 1_800_000_000, status)
                });
            }
            e
        };
        let gone = transition(&events[0], r, 7, ENDED_MS, Gone);
        let back = transition(&events[1], r, 7, ENDED_MS, Back);
        let horizon = retention(r, 7, (1_600_000_000, 1_600_000_500), 3);
        for last in [
            Some((r, Status::Interrupted)),
            Some((r, Status::Inconsistent)),
            Some((r, Status::Open)),
            Some((relays[1], Status::Ok)),
            None,
        ] {
            let (mut a, mut b) = (epoch(last), epoch(last));
            a.push_transition(gone);
            b.push_retention(horizon.clone());
            for (mut e, refused) in [(a, "transitions"), (b, "retention")] {
                testkit::seal(&mut e, SEAL_MS, W_MS);
                for _ in 0..2 {
                    let error = w.commit(&e).await.unwrap_err();
                    assert!(
                        matches!(error, Error::NoOkFinalRow { table, session: 7 } if table == refused),
                        "{last:?} {refused}: {error}"
                    );
                    assert_eq!(error.exit_code(), 1);
                }
            }
        }
        for table in [
            "relays",
            "by_arrival",
            "events",
            "sightings",
            "transitions",
            "retention",
            "sessions",
        ] {
            assert_eq!(
                ch_count(&db, &format!("SELECT count() FROM {table}")).await,
                0,
                "{table}"
            );
        }
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);

        let mut good = epoch(Some((r, Status::Ok)));
        good.push_transition(gone);
        good.push_transition(back);
        good.push_retention(horizon.clone());
        good.push_retention(Retention {
            t_min: 1_600_000_900,
            n: 4,
            skipped: vec![(0, 0), (2, u16::MAX)],
            ..horizon
        });
        testkit::seal(&mut good, SEAL_MS, W_MS);
        w.commit(&good).await.unwrap();
        let mut want = vec![transition_row(&gone), transition_row(&back)];
        want.sort();
        assert_eq!(transitions(&db).await, want);
        assert_eq!(
            retentions(&db).await,
            [(1_600_000_500, 3), (1_600_000_900, 4)].map(|(t_min, n)| {
                (r.0, ENDED_MS, 7, "anon".to_owned(), 1_600_000_000, t_min, n)
            })
        );
        for of in ["skipped = [(20000, 29999)] AND kind IS NULL", "kind = 1"] {
            let rows = format!("SELECT count() FROM retention WHERE {of}");
            assert_eq!(ch_count(&db, &rows).await, 1, "{of}");
        }
        assert_eq!(
            ch_count(
                &db,
                "SELECT compared FROM sessions FINAL WHERE id = 7 AND status = 'ok'"
            )
            .await,
            12_345
        );

        let run = Run::start(&db, SEAL_MS, bigbrotr_store::chain::COLD_QUOTA_MAX).await;
        run.send(Item::Transition(transition(
            &events[0], relays[1], 8, ENDED_MS, Gone,
        )))
        .await;
        run.send(Item::Session(
            session(8, r, 0, 1, Status::Ok),
            Stream::History,
            Change::Keep,
        ))
        .await;
        drop(run.tx);
        let error = run.chain.await.unwrap().unwrap_err();
        assert!(
            matches!(
                error,
                Error::NoOkFinalRow {
                    table: "transitions",
                    session: 8
                }
            ),
            "{error}"
        );
        assert_eq!(transitions(&db).await, want);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    // Property: the `pos` statement of a start sets the live `pos` of each relay to the earliest of W, its `pinned`
    // time and its `pos`: a relay with no cursor row or no position gets W, an older gap keeps its start, a `pinned`
    // time before W wins and stays. A relay outside the run with a cursor gets the same, and is not returned.
    // With no `batch` row of collect, or with only rows of `w` 0, nothing is written. Source of truth:
    // docs/spec/collect.md#live (the `pos` statement), the `cursor` rows read by SQL against the values the test set.
    #[tokio::test]
    async fn live_gaps_take_the_earliest() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 6).await;
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let pg = db.postgres();
        // r[0] no position; r[1] a gap 100 ms before W; r[2] `pinned` before W; r[3] `pinned` after W; r[4] no row;
        // r[5] outside the run, with no position.
        for (relay, pos, pinned) in [
            (r[0], None, None),
            (r[1], Some(W_MS - 100), None),
            (r[2], Some(W_MS - 100), Some(W_MS - 200)),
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
        assert_eq!(w.live_gaps(run).await.unwrap(), HashMap::new());
        let mut zero = testkit::epoch(1);
        testkit::seal(&mut zero, SEAL_MS, 0);
        w.commit(&zero).await.unwrap();
        assert_eq!(w.live_gaps(run).await.unwrap(), HashMap::new());
        assert_eq!(live_cursors(&db).await, before);

        let mut epoch = testkit::epoch(2);
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        w.commit(&epoch).await.unwrap();
        let want = HashMap::from([
            (r[0], W_MS),
            (r[1], W_MS - 100),
            (r[2], W_MS - 200),
            (r[3], W_MS),
            (r[4], W_MS),
        ]);
        assert_eq!(w.live_gaps(run).await.unwrap(), want);
        assert_eq!(
            live_cursors(&db).await,
            vec![
                (key(r[0]), Some(W_MS), None),
                (key(r[1]), Some(W_MS - 100), None),
                (key(r[2]), Some(W_MS - 200), Some(W_MS - 200)),
                (key(r[3]), Some(W_MS), Some(W_MS + 1)),
                (key(r[4]), Some(W_MS), None),
                (key(r[5]), Some(W_MS), None),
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
        for table in ["events", "sightings"] {
            let days: Vec<u16> = db
                .clickhouse()
                .query(&format!("SELECT DISTINCT ins FROM {table}"))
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
    // sighting; a lean row keeps no content and a meta row no signature or content, and none of the tags `t`.
    // Source of truth: the rows of events and sightings read by the test, and NIP-01 for the stored fields.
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
                session: SessionId(1),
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
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 6);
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
    // with a sighting per copy; a body of a stored id keeps the earliest stored `ins` given for it, also after a new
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
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 8);
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 3);
        db.known_by_the_rule().await;
    }

    // Property: the window of a final row is what the session covers: for every method and every one of the eleven
    // statuses, with `missing` 0, 1, 3 and 10, a refusal, a violation, an inconsistency, and a `neg` session that is
    // neither `ok` nor `no_credit` write `t_from = t_to`; an open row and every other final row keep the window, so an
    // `ok` `neg` row and one that was cut (`no_credit`) keep it with any `missing`. The relay of these rows has no row in the record before them. Source of truth: the
    // "Covers" column of the status tables of data.md#sessions and collect.md#sessions with the rule of a `neg` session,
    // written out here as `KEPT`, and the rows read by SQL.
    #[tokio::test]
    async fn final_row_covers_what_it_read() {
        // The statuses whose final row keeps the window, per method: live, req, neg. `open` is "not yet": its row
        // keeps the asked window until the final row replaces it.
        const KEPT: [(&str, bool, bool, bool); 11] = [
            ("open", true, true, true),
            ("ok", true, true, true),
            ("interrupted", true, true, false),
            ("saturated", true, true, false),
            ("refused_auth", false, false, false),
            ("refused_size", false, false, false),
            ("refused_age", false, false, false),
            ("refused", true, true, false),
            ("violation", false, false, false),
            ("no_credit", true, true, true),
            ("inconsistent", false, false, false),
        ];
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut epoch = testkit::epoch(1);
        let mut want = Vec::new();
        let mut id = 0;
        for method in [SessionMethod::Live, SessionMethod::Req, SessionMethod::Neg] {
            for status in Status::ALL {
                for missing in [0, 1, 3, 10] {
                    id += 1;
                    epoch.push_session(SessionRow {
                        method,
                        missing,
                        ..session(id, relay, 100, 200, status)
                    });
                    let name = status.as_str();
                    let &(_, live, req, neg) = KEPT.iter().find(|k| k.0 == name).unwrap();
                    let kept = match method {
                        SessionMethod::Live => live,
                        SessionMethod::Req => req,
                        SessionMethod::Neg => neg,
                    };
                    want.push((
                        id,
                        name.to_owned(),
                        missing,
                        if kept { 100 } else { 200 },
                        200_u64,
                    ));
                }
            }
        }
        testkit::seal(&mut epoch, SEAL_MS, SEAL_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        let rows: Vec<(u64, String, u64, u64, u64)> = db
            .clickhouse()
            .query("SELECT id, toString(status), missing, t_from, t_to FROM sessions FINAL ORDER BY id")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows, want);
        assert_eq!(ch_count(&db, "SELECT count() FROM relays FINAL").await, 1);
    }

    /// The final `ok` row of the `neg` session `id` over `[100, 200)`, with `missing` and `unserved` as given.
    fn neg_ok(id: u64, relay: RelayId, missing: u64, unserved: Vec<EventId>) -> SessionRow {
        SessionRow {
            method: SessionMethod::Neg,
            missing,
            unserved,
            ..session(id, relay, 100, 200, Status::Ok)
        }
    }

    /// A row of `sessions FINAL`: status, window, `missing`, and `unserved` in hex.
    #[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
    struct NegRow {
        status: String,
        t_from: u64,
        t_to: u64,
        missing: u64,
        unserved: Vec<String>,
    }

    impl NegRow {
        fn of(status: &str, t_from: u64, missing: u64, unserved: &[EventId]) -> NegRow {
            NegRow {
                status: status.to_owned(),
                t_from,
                t_to: 200,
                missing,
                unserved: unserved.iter().map(|e| hex::encode_upper(e.0)).collect(),
            }
        }
    }

    /// The rows of session `id` in `sessions FINAL` as `client` reads them.
    async fn neg_row(client: &clickhouse::Client, id: u64) -> Vec<NegRow> {
        client
            .query(
                "SELECT toString(status) AS status, t_from, t_to, missing, \
                 arrayMap(x -> hex(x), unserved) AS unserved FROM sessions FINAL WHERE id = ?",
            )
            .bind(id)
            .fetch_all()
            .await
            .unwrap()
    }

    // Property: race: the open row of a `neg` session, then its final `ok` row with `missing` 1 and `unserved` [E] in
    // a later epoch, leave one row in `sessions FINAL` with the whole window and `unserved` [E]: when that epoch is
    // committed twice (a retried commit), and when its first commit fails at the `sessions` step (the open row stands)
    // or at the `batch` step after the final row is in ClickHouse (a writer that dies after it wrote the window), with a
    // merge before the retry. A row of `sessions` is one insert, so no state of FINAL holds half a window. Source of
    // truth: data.md#sessions ("an `ok` `neg` row covers its window with its count in `missing`"), the row sent by the
    // test, and `sessions FINAL` read by SQL.
    #[tokio::test]
    async fn neg_unserved_row_replaced() {
        let e = EventId([0xe5; 32]);
        for fault in [None, Some("sessions"), Some("batch")] {
            let db = TempDb::without_fsync().await;
            let relay = relays(&db, 1).await[0];
            let mut w = db.writer().await;
            let mut first = testkit::epoch(1);
            first.push_session(SessionRow {
                method: SessionMethod::Neg,
                ..session(7, relay, 100, 200, Status::Open)
            });
            testkit::seal(&mut first, SEAL_MS, W_MS);
            w.commit(&first).await.unwrap();
            let open = NegRow::of("open", 100, 0, &[]);
            assert_eq!(
                neg_row(db.clickhouse(), 7).await,
                std::slice::from_ref(&open),
                "{fault:?}"
            );

            let mut second = testkit::epoch(2);
            second.push_session(neg_ok(7, relay, 1, vec![e]));
            testkit::seal(&mut second, SEAL_MS, SEAL_MS);
            let kept = NegRow::of("ok", 100, 1, &[e]);
            if let Some(step) = fault {
                refuse(&db, step).await;
                assert!(w.commit(&second).await.is_err(), "{step}");
                let now = neg_row(db.clickhouse(), 7).await;
                assert_eq!(
                    now,
                    [if step == "sessions" {
                        open.clone()
                    } else {
                        kept.clone()
                    }],
                    "{step}"
                );
                db.clickhouse()
                    .query("OPTIMIZE TABLE sessions FINAL")
                    .execute()
                    .await
                    .unwrap();
                allow(&db, step).await;
            }
            assert_eq!(w.commit(&second).await.unwrap().epoch, 2, "{fault:?}");
            assert_eq!(w.commit(&second).await.unwrap().epoch, 2, "{fault:?}");
            assert_eq!(
                neg_row(db.clickhouse(), 7).await,
                std::slice::from_ref(&kept),
                "{fault:?}"
            );
            db.clickhouse()
                .query("OPTIMIZE TABLE sessions FINAL")
                .execute()
                .await
                .unwrap();
            assert_eq!(neg_row(db.clickhouse(), 7).await, [kept], "{fault:?}");
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM batch WHERE epoch = 2").await,
                1,
                "{fault:?}"
            );
        }
    }

    // Property: hostile: an `ok` `neg` row keeps its window and stores `missing` and `unserved` as sent, in their
    // order, with `missing` 0 and no id, `missing` 100 with 100 ids (the limit of the list), `missing` 1,000 with 100
    // ids (above it), and `missing` at the largest `UInt64`; restricted: the writer is the user `collect`
    // (`TempDb::writer`), and the rows read back as `collect` and as `reader`, each with the grants its migrations
    // give, equal the rows read as the admin. Source of truth: data.md#sessions (`unserved`: the first 100 ids; an `ok` `neg` row covers its window),
    // the rows sent by the test, and `sessions FINAL` read by SQL as the admin.
    #[tokio::test]
    async fn neg_unserved_hostile_restricted() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        // 100 distinct ids (37 is odd, so `i × 37` is a bijection of the bytes), the first all zero bytes and the last
        // all 0xff, the edges of a `FixedString(32)`.
        let mut list: Vec<EventId> = (0..100_u8)
            .map(|i| EventId([i.wrapping_mul(37) ^ 0xa5; 32]))
            .collect();
        list[0] = EventId([0; 32]);
        list[99] = EventId([0xff; 32]);
        let ids = |n: usize| list[..n].to_vec();
        let cases: [(u64, Vec<EventId>); 4] = [
            (0, Vec::new()),
            (100, ids(100)),
            (1_000, ids(100)),
            (u64::MAX, ids(100)),
        ];
        let mut epoch = testkit::epoch(1);
        for (k, (missing, unserved)) in cases.iter().enumerate() {
            epoch.push_session(neg_ok(
                10 + u64::try_from(k).unwrap(),
                relay,
                *missing,
                unserved.clone(),
            ));
        }
        testkit::seal(&mut epoch, SEAL_MS, SEAL_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        for (k, (missing, unserved)) in cases.iter().enumerate() {
            let id = 10 + u64::try_from(k).unwrap();
            let want = NegRow::of("ok", 100, *missing, unserved);
            let admin = neg_row(db.clickhouse(), id).await;
            assert_eq!(admin, [want], "missing {missing}");
            for user in ["collect".to_owned(), db.reader().await] {
                assert_eq!(
                    neg_row(&db.clickhouse_as(&user), id).await,
                    admin,
                    "{user}: missing {missing}"
                );
            }
        }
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
                session: SessionId(1),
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
            session: SessionId(1),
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
            "sightings",
            "id_index",
            "tags",
            "sessions",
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
            "sightings",
            "id_index",
            "tags",
            "sessions",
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
    // `chain_ms`, for an epoch with rows and one with none; at least the 2 s deadline when a locator waits past it, also
    // on the retry of a transaction that failed after the ClickHouse steps, which runs no step again and whose
    // `chain_ms` still holds the time of those steps. Source of truth: the deadline of docs/spec/flow.md#epoch (step
    // 3), a ClickHouse whose table settings delay each insert into `tags` by 6 s, and the mark of the skipped step read
    // by SQL.
    #[tokio::test]
    async fn ack_locator_time() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator};
        const DEADLINE_MS: u32 = 2_000;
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
                &w.commit(&walk(n, &synthetic(20), &relays, 1_000 * n))
                    .await
                    .unwrap(),
            );
        }
        let mut empty = testkit::epoch(4);
        testkit::seal(&mut empty, SEAL_MS, W_MS);
        within(&w.commit(&empty).await.unwrap());
        assert!(marked_day::list(db.postgres()).await.unwrap().is_empty());

        // A slow ClickHouse: each insert into `tags` waits 6 s, past the deadline.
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
             max_delay_to_insert = 6, min_delay_to_insert_ms = 6000",
        )
        .execute()
        .await
        .unwrap();
        let ack = w
            .commit(&walk(5, &synthetic(20), &relays, 5_000))
            .await
            .unwrap();
        within(&ack);
        assert!(ack.locators_ms >= DEADLINE_MS, "{ack:?}");
        let marks = marked_day::list(db.postgres()).await.unwrap();
        assert_eq!(
            marks.iter().map(|m| m.tbl).collect::<Vec<_>>(),
            [Locator::Tags]
        );

        // The transaction fails after the skip; its retry acknowledges the epoch with the time of the first steps.
        let epoch = walk(6, &synthetic(20), &relays, 6_000);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&epoch).await.is_err());
        db.allow_insert_postgres("batch").await;
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(ack.epoch, 6);
        within(&ack);
        assert!(ack.locators_ms >= DEADLINE_MS, "{ack:?}");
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

    // Property: session ids come in blocks of 1,000 from the sequence and two processes never get the same id.
    // Source of truth: the sequence session_id, read by the test.
    #[tokio::test]
    async fn session_ids_never_repeat() {
        let db = TempDb::without_fsync().await;
        let (mut a, mut b) = (
            db.writer().await.session_ids(),
            db.writer().await.session_ids(),
        );
        let mut seen = HashSet::new();
        for _ in 0..1_500 {
            assert!(seen.insert(a.next().await.unwrap()));
            assert!(seen.insert(b.next().await.unwrap()));
        }
        // 1,500 ids each: two blocks each, four values of the sequence.
        assert_eq!(pg_count(&db, "SELECT last_value FROM session_id").await, 4);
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

// Property: a chain whose writer has provenance `off` writes the body of each event once and no sighting, no
// `neg` sighting and no `samples` row; every copy after the first of its id is counted in `Ack::copies`, never
// written. 1,000 events, each served by 3 relays (the copies of replay relays), give 1,000 `events` rows, 0
// `sightings`, 0 `samples` and 2,000 counted copies; the sessions of the relays are still written.
// Source of truth: docs/spec/collect.md#levels (the `provenance = "off"` row: no sightings, copies after the first are
// counted and not written), #nip77 (no `neg` sightings, no samples) and the rows of both engines read by SQL.
#[tokio::test]
async fn provenance_off_writes_no_sightings() {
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
    for (k, &r) in served.iter().enumerate() {
        tx.send(bigbrotr_store::chain::Item::Session(
            session(9_000 + u64::try_from(k).unwrap(), r, 1, 2, Status::Ok),
            Stream::History,
            Change::Keep,
        ))
        .await
        .unwrap();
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
    assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
    assert_eq!(ch_count(&db, "SELECT count() FROM samples").await, 0);
    assert_eq!(ch_count(&db, "SELECT count() FROM sessions").await, 3);
    assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);

    // The same events with provenance `all`: 3 sightings each, and no copy counted.
    let db = TempDb::without_fsync().await;
    let ids = relays(&db, 3).await;
    let ack = db
        .writer()
        .await
        .commit(&walk(1, &events[..10], &ids, 1_000))
        .await
        .unwrap();
    assert_eq!(ack.copies, 0);
    assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 30);
}

// Property: an epoch with provenance `off` that holds a sighting row, or a sample, a transition or a horizon beside its
// final row, is refused before any step: an error, no row in either engine and no `batch` row, also when it is sent
// again (a retry after a kill); the writer then commits an epoch with provenance `off` and no sighting. Source of
// truth: docs/spec/collect.md#levels (no sighting with provenance `off`) and the rows read by SQL.
#[tokio::test]
async fn refuses_sighting_when_off() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 1).await;
    let events = synthetic(2);
    let mut w = db.writer().await;
    // One sighting pushed while the epoch was `all`, then the epoch turned `off`: the row that a bug would push.
    let mut bad = walk(1, &events[..1], &relays, 1_000);
    testkit::provenance_off(&mut bad);
    for _ in 0..2 {
        let e = w.commit(&bad).await.unwrap_err();
        assert!(
            matches!(
                e,
                bigbrotr_store::Error::ProvenanceOffRow {
                    table: "sightings",
                    rows: 1
                }
            ),
            "{e}"
        );
        assert_eq!(e.exit_code(), 1);
    }
    // A sample beside its final row in an epoch with provenance `off` and no sighting: refused the same way.
    let mut sampled = walk_off(1, &events[..1], &relays, 9_000);
    sampled
        .push_sample(off_sample(relays[0], &events[0]))
        .unwrap();
    let e = w.commit(&sampled).await.unwrap_err();
    assert!(
        matches!(
            e,
            bigbrotr_store::Error::ProvenanceOffRow {
                table: "samples",
                rows: 1
            }
        ),
        "{e}"
    );
    // A transition and a horizon beside their `ok` final row: refused the same way.
    let state = bigbrotr_core::doc::TransitionState::Gone;
    let mut gone = walk_off(1, &events[..1], &relays, 9_000);
    gone.push_transition(transition(&events[0], relays[0], 9_000, ENDED_MS, state));
    let mut horizon = walk_off(1, &events[..1], &relays, 9_000);
    horizon.push_retention(retention(relays[0], 9_000, (0, 1), 1));
    for (epoch, refused) in [(gone, "transitions"), (horizon, "retention")] {
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ProvenanceOffRow { table, rows: 1 } if table == refused),
            "{refused}: {e}"
        );
    }
    for table in [
        "by_arrival",
        "events",
        "sightings",
        "sessions",
        "samples",
        "transitions",
        "retention",
        "relays",
        "id_index",
    ] {
        assert_eq!(
            ch_count(&db, &format!("SELECT count() FROM {table}")).await,
            0,
            "{table}"
        );
    }
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
    assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);

    let ack = w
        .commit(&walk_off(1, &events, &relays, 1_000))
        .await
        .unwrap();
    assert_eq!((ack.epoch, ack.copies), (1, 0));
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 2);
    assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
}

/// One sample of `ev` in session 9,000 of `relay`, as collect sends it after a NIP-77 or REQ walk.
fn off_sample(relay: RelayId, ev: &Event) -> bigbrotr_store::writer::SampleRow {
    bigbrotr_store::writer::SampleRow {
        relay,
        session: SessionId(9_000),
        id: ev.id,
        created_at: ev.created_at,
        kind: ev.kind,
        claim: bigbrotr_store::writer::Claim::Known,
        outcome: bigbrotr_store::writer::SampleOutcome::Served,
        asked_at_ms: 1_796_860_000_002,
    }
}

// Property: a chain whose writer has provenance `off` ends with `Err(ProvenanceOffRow)` at the first `Item::Announced`
// (table `sightings`), `Item::Sample` (`samples`), `Item::Transition` (`transitions`) or `Item::Retention`
// (`retention`), in a release build too: the refusal is at intake, before any epoch holds the row. It never sends an
// epoch again, so collect exits 1, and no row of its open epoch is written in either engine. The same `Item::Announced`
// to a writer with provenance `all` is a `neg` sighting. Source of truth: docs/spec/collect.md#nip77 (with provenance
// `off`: no `neg` sightings, no samples), docs/spec/code.md#errors (a broken invariant is fatal: exit 1) and the rows
// read by SQL.
#[tokio::test]
async fn chain_refuses_per_relay_rows_when_off() {
    let db = TempDb::without_fsync().await;
    let served = relays(&db, 2).await;
    let ev = &synthetic(1)[0];
    let mut map = bigbrotr_store::dedupe::Recent::default();
    let first = copy(ev, served[0], 1_796_860_000_000);
    map.enter(&first, 1);
    let announced = || bigbrotr_store::chain::Item::Announced {
        id: map.known_id(&ev.id).unwrap(),
        relay: served[1],
        access: Access::Anon,
        recv_ms: 1_796_860_000_001,
    };
    let cases = [
        (announced(), "sightings"),
        (
            bigbrotr_store::chain::Item::Sample(off_sample(served[0], ev)),
            "samples",
        ),
        (
            Item::Transition(transition(
                ev,
                served[0],
                9_000,
                ENDED_MS,
                bigbrotr_core::doc::TransitionState::Gone,
            )),
            "transitions",
        ),
        (
            Item::Retention(retention(served[0], 9_000, (0, 1), 1)),
            "retention",
        ),
    ];
    for (item, table) in cases {
        let writer = db
            .writer()
            .await
            .with_provenance(bigbrotr_core::doc::Provenance::Off)
            .with_inputs(bigbrotr_store::chain::Inputs {
                clock: std::sync::Arc::new(testkit::Manual::new(SEAL_MS)),
                ..bigbrotr_store::chain::Inputs::default()
            });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(testkit::one_lane(rx, writer, acks));
        tx.send(bigbrotr_store::chain::Item::Copy(
            copy(ev, served[0], 1_796_860_000_000),
            Seen::New,
            permit(),
        ))
        .await
        .unwrap();
        tx.send(item).await.unwrap();
        // A hang guard only: before the fix the chain kept the row and never returned.
        let e = tokio::time::timeout(std::time::Duration::from_secs(120), chain)
            .await
            .unwrap_or_else(|_| panic!("{table}: the chain did not end"))
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(
                e,
                bigbrotr_store::Error::ProvenanceOffRow {
                    table: t,
                    rows: 1
                } if t == table
            ),
            "{e}"
        );
        assert_eq!(e.exit_code(), 1);
        assert!(ack.borrow().is_none());
        for t in ["events", "sightings", "samples", "relays"] {
            assert_eq!(
                ch_count(&db, &format!("SELECT count() FROM {t}")).await,
                0,
                "{table}: {t}"
            );
        }
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);
    }

    // Provenance `all`: the body, its sighting and the `neg` sighting of the second relay.
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let (acks, _ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
    tx.send(bigbrotr_store::chain::Item::Copy(
        copy(ev, served[0], 1_796_860_000_000),
        Seen::New,
        permit(),
    ))
    .await
    .unwrap();
    tx.send(announced()).await.unwrap();
    drop(tx);
    chain.await.unwrap().unwrap();
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 1);
    assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 2);
}

// Property: a `neg` sighting pushed into an epoch with provenance `off` is a bug that a debug build stops at once
// (`debug_assert`); a release build keeps the row and the commit refuses the epoch (`refuses_sighting_when_off`).
// Source of truth: docs/spec/collect.md#nip77 (no `neg` sightings with provenance `off`).
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a sighting in an epoch with provenance off")]
fn announced_when_off_is_a_bug() {
    let e = &synthetic(1)[0];
    let mut map = bigbrotr_store::dedupe::Recent::default();
    let a = copy(e, RelayId(1), 1_796_860_000_000);
    map.enter(&a, 1);
    let mut epoch = testkit::epoch(1);
    testkit::provenance_off(&mut epoch);
    epoch.push_announced(
        map.known_id(&e.id).unwrap(),
        RelayId(2),
        Access::Anon,
        1_796_860_000_001,
    );
}
