//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;
use std::sync::OnceLock;

use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Access, Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, CursorMove, Epoch, SessionMethod, SessionRow, Stream};
use sha2::{Digest, Sha256};

/// 2026-12-09 23:59:59.900 UTC, the last 100 ms of day 20796: every commit of these tests runs on a later day.
const SEAL_MS: i64 = 1_796_860_799_900;
const SEAL_DAY: u16 = 20_796;
/// The W of the producer at that seal: 5 min earlier, so a test that finds the seal time as W fails.
const W_MS: i64 = SEAL_MS - 300_000;

/// The steps of the chain, in order, by the table each one inserts into; `batch` is the PostgreSQL transaction.
const STEPS: [&str; 7] = [
    "relays",
    "events",
    "sightings",
    "id_index",
    "tags",
    "sessions",
    "batch",
];

fn policy() -> &'static KindPolicy {
    static POLICY: OnceLock<KindPolicy> = OnceLock::new();
    POLICY.get_or_init(|| KindPolicy::all(Level::Full))
}

/// The copy of `e` that `relay` served, through the one door to the writer.
fn copy(e: &Event, relay: RelayId, recv_ms: i64) -> Admitted {
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: e.to_json().into(),
        recv_ms,
    };
    admit(&r, policy(), 1 << 20, |_| None).unwrap()
}

/// `n` relays in the registry of `db`, ids in the order of their URLs.
async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// The copy of `e` that `relay` served, admitted as a known id whose signature fingerprint matches: `admit` checks
/// the id and not the signature (docs/spec/collect.md#verification-chain, step 8), so `e` may carry the signature of
/// other content. The store tests have no signer, and the writer stores what `admit` passed.
fn known_copy(e: &Event, relay: RelayId, recv_ms: i64) -> Admitted {
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: e.to_json().into(),
        recv_ms,
    };
    let digest: [u8; 32] = Sha256::digest(e.sig).into();
    admit(&r, policy(), 1 << 20, |_| digest[..8].try_into().ok()).unwrap()
}

/// One epoch of a REQ walk: every event served by every relay, each relay's final `ok` session over the window,
/// and its history cursor at the oldest `created_at` of the window.
fn walk(number: u64, events: &[Event], relays: &[RelayId], first_session: u64) -> Epoch {
    walk_of(number, events, relays, first_session, copy)
}

/// `walk` with the copies made by `admitted`.
fn walk_of(
    number: u64,
    events: &[Event],
    relays: &[RelayId],
    first_session: u64,
    admitted: fn(&Event, RelayId, i64) -> Admitted,
) -> Epoch {
    let mut epoch = testkit::epoch(number);
    for (i, e) in events.iter().enumerate() {
        for (k, &r) in relays.iter().enumerate() {
            let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
            epoch.push(admitted(e, r, recv), Seen::New);
        }
    }
    let t_from = events.iter().map(|e| e.created_at).min().unwrap_or(0);
    let t_to = events.iter().map(|e| e.created_at).max().unwrap_or(0) + 1;
    for (k, &r) in relays.iter().enumerate() {
        epoch.push_session(session(
            first_session + u64::try_from(k).unwrap(),
            r,
            t_from,
            t_to,
            Status::Ok,
        ));
        epoch.push_cursor(CursorMove {
            relay: r,
            stream: Stream::History,
            pos: i64::try_from(t_from).unwrap(),
        });
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    epoch
}

fn session(id: u64, relay: RelayId, t_from: u64, t_to: u64, status: Status) -> SessionRow {
    SessionRow {
        id: SessionId(id),
        relay,
        access: Access::Anon,
        method: SessionMethod::Req,
        filter: "{}".to_owned(),
        t_from,
        t_to,
        started_ms: 1_796_860_000_000,
        ended_ms: if status == Status::Open {
            0
        } else {
            1_796_860_700_000
        },
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 1,
        rejected: vec![("bad_sig".to_owned(), 1)],
        unserved: Vec::new(),
        tls: true,
        status,
    }
}

async fn refuse(db: &TempDb, step: &str) {
    if step == "batch" {
        db.refuse_insert_postgres("batch").await;
    } else {
        db.revoke_insert(step).await;
    }
}

async fn allow(db: &TempDb, step: &str) {
    if step == "batch" {
        db.allow_insert_postgres("batch").await;
    } else {
        db.grant_insert(step).await;
    }
}

async fn ch_count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

async fn pg_count(db: &TempDb, sql: &str) -> i64 {
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

/// `sightings_without_event`: a sighting whose id has no body (docs/spec/data.md#write-chain).
async fn sightings_without_event(db: &TempDb) -> u64 {
    ch_count(
        db,
        "SELECT count() FROM sightings LEFT ANTI JOIN events USING id",
    )
    .await
}

/// `cursors_beyond_acknowledged`: a history cursor that no closed history session of its relay reaches.
async fn cursors_beyond_acknowledged(db: &TempDb) -> usize {
    let cursors: Vec<(i32, i64)> = db
        .postgres()
        .query(
            "SELECT relay, pos FROM cursor WHERE stream = 'history'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let sessions: Vec<(u32, u64)> = db
        .clickhouse()
        .query("SELECT relay, t_from FROM sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open'")
        .fetch_all()
        .await
        .unwrap();
    cursors
        .iter()
        .filter(|(relay, pos)| {
            !sessions.iter().any(|(r, t_from)| {
                i64::from(*r) == i64::from(*relay) && i64::try_from(*t_from).unwrap() <= *pos
            })
        })
        .count()
}

/// Every row of both engines, after the merge, as the bytes of TSV (binary columns as they are): equal dumps are
/// equal records. The discovery time of a relay is the time of `relay_id` and the chain time a measure, so neither
/// is compared.
async fn dump(db: &TempDb) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for (table, columns) in [
        ("relays", "* EXCEPT (discovered_at)"),
        ("events", "*"),
        ("sightings", "*"),
        ("id_index", "*"),
        ("tags", "*"),
        ("sessions", "*"),
    ] {
        let text = db
            .clickhouse()
            .query(&format!("SELECT {columns} FROM {table} FINAL ORDER BY ALL"))
            .fetch_bytes("TSV")
            .unwrap()
            .collect()
            .await
            .unwrap();
        out.push((table.to_owned(), text.to_vec()));
    }
    for sql in [
        "SELECT epoch::text, writer, w::text, ins::text, rows::text FROM batch ORDER BY epoch",
        "SELECT relay::text, stream, pos::text, coalesce(pinned::text, '') FROM cursor ORDER BY relay, stream",
    ] {
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        let text: Vec<String> = rows
            .iter()
            .map(|r| {
                (0..r.len())
                    .map(|i| r.get::<_, String>(i))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect();
        out.push((sql.to_owned(), text.join("\n").into_bytes()));
    }
    out
}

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

/// `lines` hold exactly one line of an acknowledged epoch, the line of `ack`: at debug level, in the span of its
/// epoch, and with no field but the rows of its `batch` row and the chain milliseconds of `ack`. The `chain_ms` of the
/// `batch` row is not the source: after a lost answer it is that of the first attempt, and the `Ack` that of the retry.
async fn one_ack_line(db: &TempDb, lines: &[log::Line], ack: &Ack) {
    let row = db
        .postgres()
        .query_one(
            "SELECT epoch, rows FROM batch WHERE epoch = $1",
            &[&i64::try_from(ack.epoch).unwrap()],
        )
        .await
        .unwrap();
    let n = |i: usize| u64::try_from(row.get::<_, i64>(i)).unwrap();
    let want = log::Line {
        level: tracing::Level::DEBUG,
        msg: log::ACKNOWLEDGED.to_owned(),
        fields: [
            ("chain_ms", Some(u64::from(ack.chain_ms))),
            ("rows", Some(n(1))),
        ]
        .into(),
        epoch: Some(n(0)),
    };
    let acks: Vec<&log::Line> = lines.iter().filter(|l| l.msg == want.msg).collect();
    assert_eq!(acks, [&want]);
}

// Property: a commit that an engine refuses at any step of the chain writes no line of an acknowledged epoch; the
// retry that is acknowledged writes exactly one, at debug level, in the span of its epoch, whose fields are the rows
// of its `batch` row and the chain milliseconds of its `Ack`, both numbers, and nothing else.
// Source of truth: the `batch` row of the epoch, read by SQL; docs/spec/code.md#logs (the span `epoch{id}`, no
// Nostr bytes in logs).
#[tokio::test]
async fn ack_line_follows_the_transaction() {
    let events = synthetic(20);
    for step in STEPS {
        let db = TempDb::new().await;
        let relays = relays(&db, 2).await;
        let epoch = walk(1, &events, &relays, 1_000);
        let mut w = db.writer().await;
        refuse(&db, step).await;
        log::take();
        assert!(w.commit(&epoch).await.is_err(), "{step}: commit passed");
        assert_eq!(log::take_acknowledged(), [], "{step}");
        allow(&db, step).await;
        let ack = w.commit(&epoch).await.unwrap();
        one_ack_line(&db, &log::take(), &ack).await;
    }
}

// Property: a chain stopped at any step acknowledges nothing and leaves no sighting without its body and no cursor
// beyond acknowledged data; once the right is back, the same epoch gives the record of a run with no fault.
// Source of truth: the invariant queries of data.md#write-chain, and the dump of a pair that ran with no fault.
#[tokio::test]
async fn chain_stops_between_inserts() {
    let events = synthetic(200);
    let want = {
        let db = TempDb::new().await;
        let relays = relays(&db, 5).await;
        db.writer()
            .await
            .commit(&walk(1, &events, &relays, 1_000))
            .await
            .unwrap();
        dump(&db).await
    };
    for step in STEPS {
        let db = TempDb::new().await;
        let relays = relays(&db, 5).await;
        let epoch = walk(1, &events, &relays, 1_000);
        let mut w = db.writer().await;
        refuse(&db, step).await;
        assert!(w.commit(&epoch).await.is_err(), "{step}: commit passed");
        assert_eq!(sightings_without_event(&db).await, 0, "{step}");
        assert_eq!(cursors_beyond_acknowledged(&db).await, 0, "{step}");
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM batch").await,
            0,
            "{step}"
        );
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM cursor").await,
            0,
            "{step}"
        );
        allow(&db, step).await;
        let ack = w.commit(&epoch).await.unwrap();
        assert_eq!(
            (ack.epoch, ack.w_ms, ack.rows),
            (1, W_MS, 200 + 200 * 5 + 5)
        );
        assert_eq!(dump(&db).await, want, "{step}");
    }
}

// Property: the inserts of one commit run in the order of the chain: relays, then one events insert per month
// partition, each with the rows of its partition only, then sightings, id_index and tags, then sessions; each
// starts after the one before finished. Source of truth: the query log of ClickHouse (start and end of every
// INSERT of the user collect in this database) and its part log (the partition and rows of the parts of each
// INSERT, as the DDL partitions them).
#[tokio::test]
async fn chain_order_events_first() {
    let db = TempDb::new().await;
    let relays = relays(&db, 3).await;
    // synthetic is in 2023-11 (from 1_700_000_000, 2023-11-14); every third event goes to 2023-12 (from
    // 1_702_000_000, 2023-12-08) with the id of its new content. The months interleave, so a writer that splits
    // the bodies by arrival and not by month fails.
    let mut events = synthetic(120);
    for (e, at) in events.iter_mut().step_by(3).zip(1_702_000_000..) {
        e.created_at = at;
        e.id = e.computed_id();
    }
    db.writer()
        .await
        .commit(&walk_of(1, &events, &relays, 1_000, known_copy))
        .await
        .unwrap();
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .unwrap();
    let log: Vec<(String, i64, i64, String)> = db
        .clickhouse()
        .query(
            "SELECT splitByChar('.', tables[1])[2], toUnixTimestamp64Micro(query_start_time_microseconds), \
             toUnixTimestamp64Micro(event_time_microseconds), query_id FROM system.query_log \
             WHERE current_database = ? AND user = 'collect' AND query_kind = 'Insert' AND type = 'QueryFinish'",
        )
        .bind(db.name())
        .fetch_all()
        .await
        .unwrap();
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
    assert_eq!(of("events").len(), 2, "{log:?}");
    let mut parts: Vec<(Vec<String>, u64)> = db
        .clickhouse()
        .query(
            "SELECT groupUniqArray(partition_id), sum(rows) FROM system.part_log \
             WHERE database = ? AND table = 'events' AND event_type = 'NewPart' AND query_id IN ? \
             GROUP BY query_id",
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
        vec![
            (vec!["202311".to_owned()], 80),
            (vec!["202312".to_owned()], 40)
        ],
        "{log:?}"
    );
    let relays_step = span(&["relays"]);
    let events_step = span(&["events"]);
    let parallel = span(&["sightings", "id_index", "tags"]);
    let sessions_step = span(&["sessions"]);
    assert!(relays_step.1 <= events_step.0, "{log:?}");
    assert!(events_step.1 <= parallel.0, "{log:?}");
    assert!(parallel.1 <= sessions_step.0, "{log:?}");
    assert_eq!(log.len(), 7, "one insert per table, two of events: {log:?}");
}

// Property: the same epoch committed twice leaves the record of one commit: equal FINAL counts and rows, and no
// sighting key twice. Source of truth: the dump after one commit, and the keys of sightings counted by ClickHouse.
#[tokio::test]
async fn epoch_retry_is_idempotent() {
    let db = TempDb::new().await;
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
    let db = TempDb::new().await;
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
            assert_eq!(
                db.store().cursor(r, Stream::History).await.unwrap(),
                Some(first),
                "{step}"
            );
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
        assert_eq!(
            db.store().cursor(r, Stream::History).await.unwrap(),
            Some(second)
        );
    }
}

// Property: `run` commits every item it was sent, in epochs numbered after the last `batch` row, and passes back
// the acknowledgement of the last one; it returns when the sender closes. Source of truth: the rows in both engines.
#[tokio::test]
async fn run_commits_every_item() {
    let db = TempDb::new().await;
    let relays = relays(&db, 3).await;
    let events = synthetic(90);
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(bigbrotr_store::chain::run(rx, db.writer().await, acks));
    for (i, e) in events.iter().enumerate() {
        let r = relays[i % 3];
        tx.send(bigbrotr_store::chain::Item::Copy(
            copy(e, r, 1_796_860_000_000),
            Seen::New,
        ))
        .await
        .unwrap();
    }
    tx.send(bigbrotr_store::chain::Item::Session(session(
        7_000,
        relays[0],
        1,
        2,
        Status::Ok,
    )))
    .await
    .unwrap();
    tx.send(bigbrotr_store::chain::Item::Cursor(CursorMove {
        relay: relays[1],
        stream: Stream::Live,
        pos: 42,
    }))
    .await
    .unwrap();
    drop(tx);
    chain.await.unwrap();
    let last = ack.borrow().unwrap();
    assert_eq!(
        i64::try_from(last.epoch).unwrap(),
        pg_count(&db, "SELECT max(epoch) FROM batch").await
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 90);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM sightings FINAL").await,
        90
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM sessions FINAL").await, 1);
    assert_eq!(
        db.store().cursor(relays[1], Stream::Live).await.unwrap(),
        Some(42)
    );
    assert_eq!(sightings_without_event(&db).await, 0);
}

// Property: `close_open_sessions` gives every open session a final `interrupted` row at W, the highest `w` of the
// batch rows of collect, and leaves closed sessions alone; a `req` session then covers nothing. Source of truth: the
// sessions FINAL rows read by the test, and the W the test sealed the epoch with.
#[tokio::test]
async fn open_sessions_close_at_w() {
    let db = TempDb::new().await;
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

// Property: W is the watermark of the producer, never the time of the seal: each epoch takes the highest
// `Item::Watermark` received before its seal, 0 before any, and an open live session closes at that W, so its window
// never claims a copy received after it. Source of truth: the watermarks the test sends, and docs/spec/collect.md
// (W: "the receive time up to which every live row of every relay is in a confirmed epoch").
#[tokio::test]
async fn run_takes_w_from_the_producer() {
    use bigbrotr_store::chain::{Item, run};
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::new().await;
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
                Item::Session(live),
                Item::Copy(copy(&events[0], relay, START + 100), Seen::New),
            ],
            0,
        ),
        // A copy received after the last watermark is in the epoch, but W stays below it; a lower watermark is
        // ignored.
        (
            vec![
                Item::Watermark(START + 200),
                Item::Copy(copy(&events[1], relay, START + 300), Seen::New),
                Item::Watermark(START + 150),
            ],
            START + 200,
        ),
    ];
    for (items, w) in runs {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (acks, ack) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(run(rx, db.writer().await, acks));
        for item in items {
            tx.send(item).await.unwrap();
        }
        drop(tx);
        chain.await.unwrap();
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
    use bigbrotr_store::chain::{Item, run};
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(3);
    let live = |e: &Event, recv_ms| {
        let r = Received {
            relay,
            session: SessionId(1),
            method: Method::Live,
            raw: e.to_json().into(),
            recv_ms,
        };
        admit(&r, policy(), 1 << 20, |_| None).unwrap()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, mut ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(run(rx, db.writer().await, acks));
    tx.send(Item::Session(SessionRow {
        method: SessionMethod::Live,
        started_ms: START,
        ..session(1, relay, 0, 0, Status::Open)
    }))
    .await
    .unwrap();
    tx.send(Item::Copy(live(&events[0], START + 100), Seen::New))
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
        tx.send(Item::Copy(live(e, recv), Seen::New)).await.unwrap();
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
    let db = TempDb::new().await;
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
    // `ins` on every row and in its `batch` row, also when its rows were pushed before the seal. Source of truth:
    // ClickHouse toDate of the seal time in UTC.
    #[tokio::test]
    async fn ins_is_the_seal_day() {
        let db = TempDb::new().await;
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
        // The rows enter an open epoch, which is sealed after them, as in chain::run.
        let walked = walk(2, &synthetic(30), &relays, 1_000);
        let mut epoch = testkit::epoch(1);
        for (i, e) in synthetic(30).iter().enumerate() {
            epoch.push(copy(e, relays[i % 2], 5), Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let mut w = db.writer().await;
        w.commit(&epoch).await.unwrap();
        w.commit(&walked).await.unwrap();
        for table in ["events", "sightings", "tags"] {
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
    // sighting; a lean row keeps no content and a meta row no tags, signature or content.
    // Source of truth: the rows of events and sightings read by the test, and NIP-01 for the stored fields.
    #[tokio::test]
    async fn one_body_per_id_and_levels() {
        let db = TempDb::new().await;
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
            let r = Received {
                relay: relays[0],
                session: SessionId(1),
                method: Method::Live,
                raw: e.to_json().into(),
                recv_ms: 9,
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
}

mod pg {
    use super::*;

    // Property: the transaction of an epoch is atomic: a backend killed inside it leaves neither the batch row nor
    // a cursor nor the line of an acknowledged epoch, and the next commit of the same epoch, on a new connection,
    // writes both rows and one line.
    // Source of truth: the batch and cursor tables, read by the test.
    #[tokio::test]
    async fn epoch_commit_is_atomic() {
        let db = TempDb::new().await;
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
        one_ack_line(&db, &log::take(), &ack).await;
    }

    // Property: an epoch number whose `batch` row another writer committed is never acknowledged, and the
    // transaction that found it moves no cursor; the `batch` row stays the other writer's. Source of truth: the
    // batch and cursor tables, read by the test, and data.md#postgresql (`w`: "all rows of this writer up to w are
    // written").
    #[tokio::test]
    async fn epoch_of_another_writer_is_refused() {
        let db = TempDb::new().await;
        let relays = relays(&db, 2).await;
        // Both writers open before either commits, so both number their first epoch 1.
        let (mut w1, mut w2) = (db.writer().await, db.writer().await);
        let epoch = |stream, relay, w_ms| {
            let mut e = testkit::epoch(1);
            e.push_cursor(CursorMove {
                relay,
                stream,
                pos: 42,
            });
            testkit::seal(&mut e, SEAL_MS, w_ms);
            e
        };
        let first = epoch(Stream::History, relays[0], 1_000_000);
        let second = epoch(Stream::Live, relays[1], 2_000_000);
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
        assert_eq!(
            db.store().cursor(relays[1], Stream::Live).await.unwrap(),
            None
        );
        assert_eq!(
            db.store().cursor(relays[0], Stream::History).await.unwrap(),
            Some(42)
        );
    }

    // Property: a transaction that committed but whose answer the writer never read is acknowledged by the retry
    // of its epoch, with no second transaction; the commit stopped between the write and its log line writes no
    // line, and the retry writes one. Source of truth: the batch and cursor tables, read by the test.
    #[tokio::test]
    async fn lost_answer_is_acknowledged() {
        let db = TempDb::new().await;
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
        one_ack_line(&db, &log::take(), &ack).await;
    }

    /// The backend of this database that waits on a lock.
    async fn waiting(db: &TempDb) -> i32 {
        loop {
            let rows = db
                .postgres()
                .query(
                    "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                    &[],
                )
                .await
                .unwrap();
            if let Some(r) = rows.first() {
                return r.get(0);
            }
        }
    }

    // Property: the collect lock admits one holder per database; the second gets exit 1 and the message of
    // collect.md#role. Source of truth: a second store on the same database, and docs/spec/collect.md#role.
    #[tokio::test]
    async fn collect_lock_is_exclusive() {
        let db = TempDb::new().await;
        db.store().collect_lock().await.unwrap();
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
        let pg = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
        let second = bigbrotr_store::Store::connect(
            &format!("{}/{}", ch.trim_end_matches('/'), db.name()),
            &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
        )
        .await
        .unwrap();
        let e = second.collect_lock().await.unwrap_err();
        assert_eq!(
            (e.exit_code(), e.to_string().as_str()),
            (1, "another collect holds this database")
        );
        // The lock holds as long as the first store is open: the same store takes it again.
        db.store().collect_lock().await.unwrap();
    }

    // Property: session ids come in blocks of 1,000 from the sequence and two processes never get the same id.
    // Source of truth: the sequence session_id, read by the test.
    #[tokio::test]
    async fn session_ids_never_repeat() {
        let db = TempDb::new().await;
        let (mut a, mut b) = (
            bigbrotr_store::pg::SessionIds::default(),
            bigbrotr_store::pg::SessionIds::default(),
        );
        let mut seen = HashSet::new();
        for _ in 0..1_500 {
            assert!(seen.insert(a.next(db.store()).await.unwrap()));
            assert!(seen.insert(b.next(db.store()).await.unwrap()));
        }
        // 1,500 ids each: two blocks each, four values of the sequence.
        assert_eq!(pg_count(&db, "SELECT last_value FROM session_id").await, 4);
    }

    // Property: relay_id inserts the host and relay rows once and gives the same id again; a new URL gets a new id.
    // Source of truth: the registry tables.
    #[tokio::test]
    async fn relay_id_is_stable() {
        let db = TempDb::new().await;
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
        let db = TempDb::new().await;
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

mod chain {
    use std::cell::RefCell;

    use bigbrotr_core::EventId;
    use bigbrotr_store::writer::Writer;
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    use super::*;

    /// The events that the random epochs take their copies from: large enough that most epochs bring new bodies,
    /// and later ones also known ids.
    const POOL: usize = 2_000;

    #[derive(Clone, Debug)]
    struct Case {
        /// Indexes into the pool; an event of an earlier acknowledged epoch may come as a known id.
        events: Vec<usize>,
        copies: usize,
        known: Vec<bool>,
        /// The step whose right is revoked for the first commit; `None`: no failure.
        fault: Option<usize>,
        new_relay: bool,
    }

    struct State {
        writer: Writer,
        relays: Vec<RelayId>,
        /// The ids whose body an acknowledged epoch wrote.
        stored: HashSet<EventId>,
        number: u64,
    }

    fn case() -> impl Strategy<Value = Case> {
        (
            prop::collection::vec(0..POOL, 1..20),
            1..4usize,
            prop::collection::vec(any::<bool>(), 20),
            prop::option::weighted(0.9, 0..STEPS.len()),
            any::<bool>(),
        )
            .prop_map(|(events, copies, known, fault, new_relay)| Case {
                events,
                copies,
                known,
                fault,
                new_relay,
            })
    }

    // Property: after every step of 200 random epochs, each with a failure injected at a random step or none,
    // no sighting is without its body; a known id brings only its sighting. Source of truth: the anti-join of
    // data.md#write-chain, run by ClickHouse after each failed and each acknowledged commit.
    #[test]
    fn no_sighting_before_its_body() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = synthetic(POOL);
        let db = rt.block_on(TempDb::new());
        let state = RefCell::new(State {
            writer: rt.block_on(db.writer()),
            relays: rt.block_on(relays(&db, 3)),
            stored: HashSet::new(),
            number: 0,
        });
        // 200 epochs in the gate (code.md#integration-with-real-engines); PROPTEST_CASES, which
        // Config::default reads, sets a longer run.
        let cases = std::env::var_os("PROPTEST_CASES").map_or(200, |_| Config::default().cases);
        let mut runner = TestRunner::new(Config {
            cases,
            ..Config::default()
        });
        runner
            .run(&case(), |c| {
                rt.block_on(one_epoch(&db, &pool, &mut state.borrow_mut(), &c));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            state.borrow().number,
            u64::from(cases),
            "every case ran one epoch"
        );
    }

    async fn one_epoch(db: &TempDb, pool: &[Event], s: &mut State, c: &Case) {
        s.number += 1;
        // A relay new to the writer, so that a failure of the relays step has a copy to refuse.
        let fresh = c.new_relay || c.fault == Some(0);
        if fresh {
            let url = canonical(&format!("wss://r{}.example.com", s.relays.len())).unwrap();
            s.relays
                .push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let mut epoch = testkit::epoch(s.number);
        let mut bodies = Vec::new();
        for (j, &i) in c.events.iter().enumerate() {
            let e = &pool[i];
            for k in 0..c.copies {
                let r = if fresh && k == 0 {
                    s.relays[s.relays.len() - 1]
                } else {
                    s.relays[(i + k) % s.relays.len()]
                };
                let a = copy(e, r, i64::try_from(s.number).unwrap());
                let seen = if s.stored.contains(&e.id) && c.known[j] {
                    Seen::Known {
                        sig8: Some(a.fingerprint()),
                    }
                } else {
                    bodies.push(e.id);
                    Seen::New
                };
                epoch.push(a, seen);
            }
        }
        epoch.push_session(session(s.number, s.relays[0], 0, 1, Status::Ok));
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        if let Some(f) = c.fault {
            refuse(db, STEPS[f]).await;
            let failed = s.writer.commit(&epoch).await;
            assert_eq!(sightings_without_event(db).await, 0, "{c:?}: {failed:?}");
            allow(db, STEPS[f]).await;
        }
        s.writer.commit(&epoch).await.unwrap();
        assert_eq!(sightings_without_event(db).await, 0, "{c:?}");
        s.stored.extend(bodies);
    }

    // Property: after an unclean stop, the open sessions close at the W that `Store::w_ms` gives, also when the
    // newest batch row is the first epoch after a restart, sealed with W 0 before any watermark. Source of truth:
    // the watermark the test sends, and docs/spec/collect.md#start-stop-crash ("open sessions close at W").
    #[tokio::test]
    async fn close_open_sessions_closes_at_w() {
        use bigbrotr_store::chain::{Item, run};
        const START: i64 = 1_796_860_000_000;
        let db = TempDb::new().await;
        let relay = relays(&db, 1).await[0];
        let live = SessionRow {
            method: SessionMethod::Live,
            started_ms: START,
            ..session(1, relay, 0, 0, Status::Open)
        };
        let runs = [
            vec![Item::Session(live), Item::Watermark(START + 500)],
            // The restart: no watermark before the seal of its first epoch.
            Vec::new(),
        ];
        for (items, w) in runs.into_iter().zip([START + 500, 0]) {
            let (tx, rx) = tokio::sync::mpsc::channel(16);
            let (acks, mut ack) = tokio::sync::watch::channel(None);
            let chain = tokio::spawn(run(rx, db.writer().await, acks));
            for item in items {
                tx.send(item).await.unwrap();
            }
            ack.changed().await.unwrap();
            assert_eq!(ack.borrow().unwrap().w_ms, w);
            // The unclean stop: the chain ends with the session still open.
            chain.abort();
            let _ = chain.await;
        }
        assert_eq!(
            pg_count(
                &db,
                "SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch ORDER BY epoch DESC LIMIT 1"
            )
            .await,
            0
        );
        let w = db.store().w_ms().await.unwrap();
        assert_eq!(w, Some(START + 500));
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        let ended: Vec<(String, i64)> = db
            .clickhouse()
            .query("SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(ended, [("interrupted".to_owned(), w.unwrap())]);
    }
}
