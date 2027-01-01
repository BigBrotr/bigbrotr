//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::keep::{Keep, Stored};
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{Access, Event, Kind, Method, Received, RelayId};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::{keys, signed, synthetic};
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::pg::rows::named_url;
use bigbrotr_store::testkit::{self, INSERT_INTO, TempDb};
use bigbrotr_store::upkeep::keep;
use bigbrotr_store::writer::{Ack, Reading, ReadingRows};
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

// Property: an epoch whose events name 200,000 addresses of one domain, before 20 relay lists that name 2,000 relays in domains
// of their own, adds 20,000 names to a full table, all of the lists among them, makes room once, and says once how many it
// left out. Another attempt of it adds no more. Source of truth: the names of the test.
#[tokio::test]
async fn an_epoch_full_of_names_holds_nothing_up() {
    let db = TempDb::new().await;
    let full = "INSERT INTO named_url (url, host, port, domain, network, named_at, named_in, next_at) \
         SELECT 'wss://h' || i || '.flood.example', 'h' || i || '.flood.example', 443, 'flood.example', 'clearnet', \
           now(), 'tag', now() FROM generate_series(1, $1) i";
    let room = i64::from(named_url::ROOM);
    let pg = db.postgres();
    pg.execute(full, &[&i32::try_from(room).unwrap()])
        .await
        .unwrap();
    let relays = relays(&db, 1).await;
    let list = |nth: u64, urls: Vec<String>| {
        let tags = urls.into_iter().map(|url| vec!["r".to_owned(), url]);
        signed(
            &keys()[0],
            1_796_774_400 + nth,
            Kind(10_002),
            tags.collect(),
            String::new(),
        )
    };
    let hundred = |nth: u64| nth * 100..(nth + 1) * 100;
    let invented = (0..1_000).map(|nth| {
        let urls = hundred(nth).map(|i| format!("wss://n{i}.invented.example/{i}"));
        list(nth, urls.collect())
    });
    let honest = (1_000..1_020).map(|nth| {
        let urls = hundred(nth).map(|i| format!("wss://relay.honest{i}.example"));
        list(nth, urls.collect())
    });
    let events: Vec<_> = invented.chain(honest).collect();
    let epoch = walk(1, &events, &relays, 1_000);
    let mut w = db.writer().await;
    refuse(&db, "events").await;
    log::take();

    let began = Instant::now();
    assert!(w.commit(&epoch).await.is_err());
    let took = began.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    allow(&db, "events").await;
    w.commit(&epoch).await.unwrap();

    let lines = log::take();
    let said = |what: &str| -> Vec<Option<u64>> {
        let lines = lines.iter().filter(|l| l.msg.contains(what));
        lines.map(|l| l.fields["names"]).collect()
    };
    assert_eq!(said("more addresses than one epoch adds"), [Some(182_000)]);
    assert_eq!(said("than there is room"), [Some(40_000)]);
    let names = "SELECT count(*) FROM named_url";
    assert_eq!(pg_count(&db, names).await, room - room / 10);
    let honest = format!("{names} WHERE domain ~ '^honest'");
    assert_eq!(pg_count(&db, &honest).await, 2_000);
}

// Property: the inserts of one commit run in the order of the chain: hosts and relays, then by_arrival and the copies of
// the tray, its events, one insert of events, which makes one part for each month partition, then copy_changes, the four
// locators and the readings of the tray, then readings: each starts after the one before finished, so what a row speaks of
// is there before it, and the tray names all that a kill can leave behind. Source of truth: the query log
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
    // The three of the tray, and hosts, relays, by_arrival, events, copy_changes, the four locators, readings.
    let log: Vec<(String, i64, i64, String)> = db
        .query_log(
            &format!(
                "SELECT {INSERT_INTO}, toUnixTimestamp64Micro(query_start_time_microseconds), \
                 toUnixTimestamp64Micro(event_time_microseconds), query_id FROM system.query_log \
                 WHERE current_database = ? AND endsWith(user, '_collect') AND query_kind = 'Insert' \
                 AND type = 'QueryFinish'"
            ),
            13,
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
    let relays_step = span(&["relay_urls"]);
    let copies = span(&["by_arrival", "tray_copy_changes"]);
    let (tray, bodies) = (span(&["tray_events"]), span(&["events"]));
    let parallel = span(&["copy_changes", "ids", "tray_readings"]);
    let readings_step = span(&["readings"]);
    assert!(hosts_step.1 <= relays_step.0, "{log:?}");
    assert!(relays_step.1 <= copies.0, "{log:?}");
    assert!(copies.1 <= tray.0, "{log:?}");
    assert!(tray.1 <= bodies.0, "{log:?}");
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
        ch_count(&db, "SELECT count() FROM copy_changes FINAL").await,
        150 * 4
    );
    // The two commits wrote every row twice; the merge keeps one of each.
    assert_eq!(
        ch_count(&db, "SELECT count() FROM copy_changes").await,
        2 * 150 * 4
    );
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
}

// Property: an epoch that is in no journal is acknowledged only after two good syncs of the disk, one after its bodies and
// one after its last row: when the second one fails all its rows are in ClickHouse, and no batch row and no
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
    for table in ["events", "copy_changes"] {
        let stop = format!("SYSTEM STOP MERGES {table}");
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let relays = relays(&db, 2).await;
    let epoch = walk(1, &synthetic(60), &relays, 1_000);
    let raw = "SELECT count() FROM copy_changes";
    let of_locators =
        "SELECT count() FROM (SELECT id8 FROM ids UNION ALL SELECT id8 FROM by_arrival)";
    let mut w = db.writer().await;
    let told = w.commit(&epoch).await.unwrap_err().to_string();
    assert!(told.contains("a test disk that fails"), "{told}");
    assert_eq!(ch_count(&db, raw).await, 120);
    assert_eq!(ch_count(&db, of_locators).await, 120);
    assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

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

// Property: `run` commits every item it was sent (copies, an announced id, a reading),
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
    tx.send(bigbrotr_store::chain::Item::Change(
        testkit::announced(map.known_id(&events[0].id).unwrap(), 1_796_860_000_000),
        relays[1],
        Access::Anon,
    ))
    .await
    .unwrap();
    let window = around(&events);
    tx.send(Item::Reading(Box::new(read(relays[1], window, 0))))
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
        ch_count(&db, "SELECT count() FROM copy_changes FINAL").await,
        91
    );
    assert_eq!(
        ch_count(
            &db,
            &format!(
                "SELECT count() FROM copy_changes FINAL WHERE method = 'neg' AND relay_url_id = {}",
                relays[1].0
            )
        )
        .await,
        1
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM readings FINAL").await, 1);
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

mod writer {
    use super::*;

    // Property: an epoch sealed at 23:59:59.900 UTC and committed on a later day carries the day of the seal in
    // `insert_day` on every row and in its `batch` row, also when its rows were pushed before the seal. Source of truth:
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
            ("events", "insert_day"),
            ("copy_changes", "insert_day"),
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
        assert!(ch_count(&db, "SELECT count() FROM lists").await > 0);
        let batch: Vec<i32> = db
            .postgres()
            .query("SELECT DISTINCT insert_day FROM batch", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(batch, [i32::from(day)]);
    }

    // Property: an epoch writes what the rule in force keeps: one row of an event, whatever the number of its copies; without
    // its text, and with its length, where the text is left out; nothing of a kind that is not kept. An event that is known
    // writes its copy alone, and a reading says nothing of the kinds that were left out. Source of truth: the rule and the
    // events written here.
    #[tokio::test]
    async fn an_epoch_stores_what_the_rule_keeps() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let keep = Keep {
            kinds: vec![
                (Selector::Kind(Kind(6)), Stored::WithoutText),
                (Selector::Kind(Kind(7)), Stored::Nothing),
            ],
            ..Keep::ALL
        };
        keep::take(db.store(), &keep, SystemTime::now())
            .await
            .unwrap();
        let mut events = synthetic(4);
        for (e, kind) in events.iter_mut().zip([1, 6, 7, 1]) {
            e.kind = Kind(kind);
            e.id = e.computed_id();
        }
        let mut epoch = testkit::epoch(0);
        for e in &events[..3] {
            for &r in &relays {
                epoch.push(known_copy(e, r, 9), Seen::New);
            }
        }
        epoch.push(
            known_copy(&events[3], relays[0], 9),
            Seen::Known { sig8: None },
        );
        let asked = [Kind(1), Kind(6), Kind(7)].into_iter().collect();
        let whole = reading(relays[0], around(&events), 1_000);
        epoch.push_reading(
            ReadingRows::new(
                &Reading {
                    kinds: asked,
                    ..whole
                },
                &[],
            )
            .unwrap(),
        );
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let mut writer = db.writer().await;
        testkit::commit(&mut writer, &mut epoch).await.unwrap();
        let ch = db.clickhouse();
        let sql = "SELECT hex(id), content, content_len FROM events ORDER BY kind";
        let bodies: Vec<(String, String, u32)> = ch.query(sql).fetch_all().await.unwrap();
        let of = |e: &Event, text: &str| {
            let len = u32::try_from(e.content.len()).unwrap();
            (id_hex(e), text.to_owned(), len)
        };
        assert_eq!(
            bodies,
            [of(&events[0], &events[0].content), of(&events[1], "")]
        );
        let sql = "SELECT toUInt64(count()) FROM copy_changes";
        assert_eq!(ch_count(&db, sql).await, 2 * 3 + 1);
        let sql = "SELECT kinds FROM readings";
        let kinds: Vec<Vec<(u16, u16)>> = ch.query(sql).fetch_all().await.unwrap();
        assert_eq!(kinds, [[(1, 1), (6, 6)]]);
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
            assert!(admit(&r, rule(), limit - 1, fingerprint).is_err());
            epoch.push(admit(&r, rule(), limit, fingerprint).unwrap(), Seen::New);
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
        assert!(admit(&r, rule(), 1 << 22, |_| None).is_err());
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Row {
            id: String,
            insert_day: u16,
            content: String,
            tags: Vec<Vec<String>>,
            sig: String,
        }
        let sql =
            "SELECT hex(id) AS id, insert_day, content, tags, hex(sig) AS sig FROM events FINAL";
        let rows: Vec<Row> = db.clickhouse().query(sql).fetch_all().await.unwrap();
        assert_eq!(rows.len(), odd.len());
        for e in &odd {
            let of_it = |row: &&Row| row.id == hex::encode_upper(e.id.0);
            let row = rows.iter().find(of_it).unwrap();
            let stored = Event {
                content: row.content.clone(),
                tags: row.tags.clone(),
                sig: hex::decode(&row.sig).unwrap().try_into().unwrap(),
                ..e.clone()
            };
            assert_eq!((row.insert_day, &stored), (SEAL_DAY, e));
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
            "copy_changes",
            "ids",
            "readings",
            "relay_urls",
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
            "relay_urls",
            "by_arrival",
            "events",
            "copy_changes",
            "ids",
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
    // insert into `ids` by 3 s.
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

        // A slow ClickHouse: each insert into `ids` waits.
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES ids").execute().await.unwrap();
        for i in 0..2 {
            ch.query(&format!(
                "INSERT INTO ids (id8, created_at, kind, pk4) VALUES ('{i}', 1, 1, 'abcd')"
            ))
            .execute()
            .await
            .unwrap();
        }
        ch.query(
            "ALTER TABLE ids MODIFY SETTING parts_to_delay_insert = 1, parts_to_throw_insert = 1000000, \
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
    // a count of what it brought nor the line of an acknowledged epoch, and the next commit of the same epoch, on a new
    // connection, writes both rows and one line.
    // Source of truth: the batch and seen tables, read by the test.
    #[tokio::test]
    async fn epoch_commit_is_atomic() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        // The test's connection holds a lock that the count of the transaction waits on, after its batch row.
        db.postgres()
            .batch_execute("BEGIN; LOCK TABLE seen IN EXCLUSIVE MODE")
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
        assert_eq!(pg_count(&db, "SELECT count(*) FROM seen").await, 0);
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(pg_count(&db, "SELECT events FROM seen").await, 20);
        assert_eq!(log::take_acknowledged(), [ack_line(&db, &ack).await]);
    }

    // Property: an epoch number whose `batch` row another writer committed is never acknowledged, and the
    // transaction that found it counts nothing; the `batch` row stays the other writer's. Source of truth: the
    // batch and seen tables, read by the test, and data.md#postgresql (`w`: "all rows of this writer up to w are
    // written").
    #[tokio::test]
    async fn epoch_of_another_writer_is_refused() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        // Both writers open before either commits, so both number their first epoch 1.
        let (mut w1, mut w2) = (db.writer().await, db.writer().await);
        let event = synthetic(1).remove(0);
        let epoch = |relay, w_ms| {
            let mut e = testkit::epoch(1);
            let known = known_copy(&event, relay, STARTED_MS);
            e.push(known, Seen::Known { sig8: None });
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
        let counted = db.postgres().query_one("SELECT relays FROM seen", &[]);
        let counted: Vec<i32> = counted.await.unwrap().get(0);
        assert_eq!(counted, [i32::try_from(relays[0].0).unwrap()]);
    }

    // Property: a transaction that committed but whose answer the writer never read is acknowledged by the retry
    // of its epoch, with no second transaction; the commit stopped between the write and its log line writes no
    // line, and the retry writes one. Source of truth: the batch and seen tables, read by the test.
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
        assert_eq!(pg_count(&db, "SELECT events FROM seen").await, 20);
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
        assert_eq!(pg_count(&db, "SELECT count(*) FROM relay_url").await, 2);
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
                "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) \
                 VALUES (4, 'import:1', timestamptz 'epoch' + $1::bigint * interval '1 millisecond', 0, 0, 0)",
                &[&(W_MS + 60_000)],
            )
            .await
            .unwrap();
        assert_eq!(db.store().w_ms().await.unwrap(), Some(second.w_ms));
    }
}
