//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId,
};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::{Key, resolve};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, Change, CursorMove, Epoch, SessionMethod, SessionRow, Stream};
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
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, policy(), 1 << 20, |_| None).unwrap()
}

/// The permit of a copy that the test sends to the chain, from a pool of its own: the test counts no pool. The chain
/// shrinks it to the bytes of the rows, which are less than 1 MiB here.
fn permit() -> Permit {
    Pool::new(1 << 20, 0, 0)
        .try_take(PoolKind::Live, 1 << 20)
        .unwrap()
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
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let digest: [u8; 32] = Sha256::digest(e.sig).into();
    admit(&r, policy(), 1 << 20, |_| digest[..8].try_into().ok()).unwrap()
}

/// One epoch of a REQ walk: every event served by every relay, each relay's final `ok` session over the window,
/// and its history cursor at the oldest `created_at` of the window.
fn walk(number: u64, events: &[Event], relays: &[RelayId], first_session: u64) -> Epoch {
    walk_of(testkit::epoch(number), events, relays, first_session, copy)
}

/// `walk` in an epoch with provenance `off`: the first copy of each event brings its body, the others are counted.
fn walk_off(number: u64, events: &[Event], relays: &[RelayId], first_session: u64) -> Epoch {
    let mut epoch = testkit::epoch(number);
    testkit::provenance_off(&mut epoch);
    walk_of(epoch, events, relays, first_session, copy)
}

/// `walk` into `epoch`, with the copies made by `admitted`.
fn walk_of(
    mut epoch: Epoch,
    events: &[Event],
    relays: &[RelayId],
    first_session: u64,
    admitted: fn(&Event, RelayId, i64) -> Admitted,
) -> Epoch {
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
            pos: Change::Set(i64::try_from(t_from).unwrap()),
            pinned: Change::Keep,
            wanted: Vec::new(),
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

// Property: the inserts of one commit run in the order of the chain: hosts and relays, then one events insert per
// month partition, each with the rows of its partition only, then sightings and the four locators, then sessions; each
// starts after the one before finished. Source of truth: the query log of ClickHouse (start and end of every INSERT
// of the user collect in this database) and its part log (the partition and rows of the parts of each INSERT, as the
// DDL partitions them).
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
        .commit(&walk_of(
            testkit::epoch(1),
            &events,
            &relays,
            1_000,
            known_copy,
        ))
        .await
        .unwrap();
    // hosts, relays, two of events, sightings, the four locators, sessions (`TempDb::query_log`).
    let log: Vec<(String, i64, i64, String)> = db
        .query_log(
            "SELECT splitByChar('.', tables[1])[2], toUnixTimestamp64Micro(query_start_time_microseconds), \
             toUnixTimestamp64Micro(event_time_microseconds), query_id FROM system.query_log \
             WHERE current_database = ? AND user = 'collect' AND query_kind = 'Insert' AND type = 'QueryFinish'",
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
    assert_eq!(of("events").len(), 2, "{log:?}");
    // Both inserts carry the one chain id of `events`: each part names its partition, so two parts of one partition
    // each, with the rows of that partition, are one insert per partition.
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
    let events_step = span(&["events"]);
    let parallel = span(&["sightings", "id_index", "tags", "by_time", "by_author"]);
    let sessions_step = span(&["sessions"]);
    assert!(hosts_step.1 <= relays_step.0, "{log:?}");
    assert!(relays_step.1 <= events_step.0, "{log:?}");
    assert!(events_step.1 <= parallel.0, "{log:?}");
    assert!(parallel.1 <= sessions_step.0, "{log:?}");
    assert_eq!(
        log.len(),
        10,
        "one insert per table, two of events: {log:?}"
    );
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

// Property: `run` commits every item it was sent (copies, an announced id, a session row, a cursor move), in epochs
// numbered after the last `batch` row, and passes back the acknowledgement of the last one; it returns when the
// sender closes. Source of truth: the rows in both engines.
#[tokio::test]
async fn run_commits_every_item() {
    let db = TempDb::new().await;
    let relays = relays(&db, 3).await;
    let events = synthetic(90);
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(bigbrotr_store::chain::run(rx, db.writer().await, acks));
    let mut map = bigbrotr_store::dedupe::Map::new();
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
        session(7_000, relays[0], 1, 2, Status::Ok),
        Change::Keep,
    ))
    .await
    .unwrap();
    tx.send(bigbrotr_store::chain::Item::Cursor(CursorMove {
        relay: relays[1],
        stream: Stream::Live,
        pos: Change::Set(42),
        pinned: Change::Keep,
        wanted: Vec::new(),
    }))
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

// Property: `open_sessions` counts the sessions whose final row is `open`, as the user `collect`, and writes nothing:
// a session with a later closed row is not counted, and the rows of both engines are the same before and after.
// Source of truth: the session rows the test committed, and raw counts read with SQL written here.
#[tokio::test]
async fn open_sessions_count_without_a_write() {
    let db = TempDb::new().await;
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
    let db = TempDb::new().await;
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
                Item::Session(live, Change::Keep),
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
        let chain = tokio::spawn(run(rx, db.writer().await, acks));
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
    use bigbrotr_store::chain::{Item, run};
    const START: i64 = 1_796_860_000_000;
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let events = synthetic(3);
    let live = |e: &Event, recv_ms| {
        let raw = e.to_json();
        let len = u64::try_from(raw.len()).unwrap();
        let r = Received {
            relay,
            session: SessionId(1),
            method: Method::Live,
            raw: raw.into(),
            recv_ms,
            permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
        };
        admit(&r, policy(), 1 << 20, |_| None).unwrap()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let (acks, mut ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(run(rx, db.writer().await, acks));
    tx.send(Item::Session(
        SessionRow {
            method: SessionMethod::Live,
            started_ms: START,
            ..session(1, relay, 0, 0, Status::Open)
        },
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
    let db = TempDb::new().await;
    let mut epoch = testkit::epoch(1);
    epoch.push(copy(&synthetic(1)[0], RelayId(77), 1), Seen::New);
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    let e = db.writer().await.commit(&epoch).await.unwrap_err();
    assert_eq!(e.to_string(), "relay 77 is not in the registry");
    assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
}

/// The invariants that `bigbrotr doctor` finds on `db`: the checks of lane store-ops, apart from the writer.
async fn invariants(db: &TempDb) -> Vec<(&'static str, u64)> {
    match (OpsCmd::Doctor {
        full: false,
        facts: Default::default(),
    })
    .run(db.store())
    .await
    .unwrap()
    {
        OpsReport::Doctor(d) => d.invariants.unwrap().list().to_vec(),
        other => panic!("not a doctor document: {other:?}"),
    }
}

/// The invariants above that are not 0.
async fn broken(db: &TempDb) -> Vec<(&'static str, u64)> {
    invariants(db)
        .await
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect()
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

fn history(relay: RelayId, pos: u64) -> CursorMove {
    CursorMove {
        relay,
        stream: Stream::History,
        pos: Change::Set(i64::try_from(pos).unwrap()),
        pinned: Change::Keep,
        wanted: Vec::new(),
    }
}

/// The copy of `e` that `relay` served, admitted at `level`.
fn copy_at(e: &Event, relay: RelayId, level: Level) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: raw.into(),
        recv_ms: 1_796_860_000_000,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, &KindPolicy::all(level), 1 << 20, |_| None).unwrap()
}

// Property: a final session row in an epoch whose `sessions` step fails is not acknowledged: no `batch` row, the
// history cursor stays where the last acknowledged epoch put it, and the open row stands. The retry of the same epoch
// writes exactly one final row, also when the failure is the PostgreSQL transaction after the `sessions` step and
// when ClickHouse merged the parts in between. doctor finds every invariant at 0 after the failed `sessions` step and
// after each acknowledged epoch. Source of truth: the `sessions` rows and the cursor read by SQL, and the invariants
// of `bigbrotr doctor` (lane store-ops).
#[tokio::test]
async fn session_gap_on_failed_epoch() {
    for step in ["sessions", "batch"] {
        let db = TempDb::new().await;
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
        first.push_cursor(history(relay, t_to));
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
        second.push_cursor(history(relay, t_from));
        testkit::seal(&mut second, SEAL_MS, SEAL_MS);
        refuse(&db, step).await;
        assert!(w.commit(&second).await.is_err(), "{step}");
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM batch WHERE epoch = 2").await,
            0,
            "{step}"
        );
        assert_eq!(
            db.store().cursor(relay, Stream::History).await.unwrap(),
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
            db.store().cursor(relay, Stream::History).await.unwrap(),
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
        let db = TempDb::new().await;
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
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ?, unhex(?), ?, 'import', ?, now64(3), 20796, 1",
        )
        .bind(created_at)
        .bind(hex::encode(id.0))
        .bind(relay.0)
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
// restricted kind and a newer sighting of another relay beside it, which are never the answer. The stores of the
// roles `collect` and `census`, with their real grants, read the same answer. Source of truth: a fold over the copies
// the test gave the writer (`newest_of`), docs/spec/collect.md#class, step 4 ("the newest known id of that relay"),
// and docs/spec/collect.md#restricted, rule 1 (no spot check samples them, "not in the probe").
#[tokio::test]
async fn newest_id_is_the_newest_own_sighting() {
    let db = TempDb::new().await;
    let r = relays(&db, 3).await;
    let (a, b, none) = (r[0], r[1], r[2]);
    let base = synthetic(1).remove(0);
    const T1: u64 = 1_700_000_000;
    const T2: u64 = 1_750_000_000;
    // (relay, created_at, kind): kind 1 is allowed; a's and `none`'s rows of the restricted kinds are newer than
    // each allowed row near them.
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
        (a, 2_300_000_000, 1),
        (a, 2_300_000_100, 1059),
        (b, T2 + 10, 1),
        (b, T1 - 10, 1),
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

    let collect = db.store_as("collect").await;
    let census = db.store_as("census").await;
    let mut untils = vec![0, u64::MAX];
    for &(_, t, _) in &times {
        untils.extend([t - 1, t, t + 1]);
    }
    untils.extend([T2 + 5, T2 + 6, T2 + 7]);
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
    // restricted kinds, a's kind 1 row at T2; the newest row of a, of kind 1059, is passed for the kind 1 row below it;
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
// stops there: it reads fewer rows than the relay has, while the sightings of another relay with newer times lie
// above them; the answer is the fold of the copies. Source of truth: `read_rows` of the query in `system.query_log`,
// and the fold `newest_of`.
#[tokio::test]
async fn newest_id_reads_backwards() {
    const N: usize = 40_000;
    let db = TempDb::new().await;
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
    let n = u64::try_from(N).unwrap();
    // a: its newest lies below the N rows of b, which the read passes, and it stops there, before a's other rows.
    // b: its newest is the last row. b below `start + 100`: the key skips the rows above it, then the read stops.
    assert!(
        read[0] >= n && read[0] < 2 * n && read[1] < n / 4 && read[2] < n / 4,
        "{read:?}"
    );
}

mod writer {
    use super::*;

    // Property: the `pos` statement of a start sets the live `pos` of each relay to the earliest of W, its `pinned`
    // time and its `pos`: a relay with no cursor row or no position gets W, an older gap keeps its start, a `pinned`
    // time before W wins and stays. A relay outside the run with a live cursor gets the same, and is not returned.
    // With no `batch` row of collect, or with only rows of `w` 0, nothing is written. Source of truth:
    // docs/spec/collect.md#live (the `pos` statement), the `cursor` rows read by SQL against the values the test set.
    #[tokio::test]
    async fn live_gaps_take_the_earliest() {
        let db = TempDb::new().await;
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
                "INSERT INTO cursor (relay, stream, pos, pinned) VALUES ($1, 'live', $2, $3)",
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

    /// The live cursors: relay, `pos`, `pinned`, by relay.
    async fn live_cursors(db: &TempDb) -> Vec<(i32, Option<i64>, Option<i64>)> {
        db.postgres()
            .query(
                "SELECT relay, pos, pinned FROM cursor WHERE stream = 'live' ORDER BY relay",
                &[],
            )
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
            let raw = e.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let r = Received {
                relay: relays[0],
                session: SessionId(1),
                method: Method::Live,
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

    // Property: an id at three levels in one epoch keeps one body row, the richest, whatever the order of the copies,
    // with a sighting per copy; a body of a stored id keeps the earliest stored `ins` given for it, also after a new
    // body of the same id in the epoch. Source of truth: the rows read by SQL, and data.md#events (one row per id,
    // the richest level, the first insert day).
    #[tokio::test]
    async fn one_row_per_id_at_the_richest_level() {
        let db = TempDb::new().await;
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
    }

    // Property: the window of a final row is what the session covers: for every method and every one of the eleven
    // statuses, with `missing` 0, 1, 3 and 10, a refusal, a violation, an inconsistency, and a `neg` session that is
    // not `ok` write `t_from = t_to`; an open row and every other final row keep the window, so an `ok` `neg` row keeps
    // it with any `missing`. The relay of these rows has no row in the record before them. Source of truth: the
    // "Covers" column of the status tables of data.md#sessions and collect.md#sessions with the all-or-nothing rule of
    // a `neg` session, written out here as `KEPT`, and the rows read by SQL.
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
            ("budget", true, true, false),
            ("inconsistent", false, false, false),
        ];
        let db = TempDb::new().await;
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
            let db = TempDb::new().await;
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
        let db = TempDb::new().await;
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
            for user in ["collect", "reader"] {
                assert_eq!(
                    neg_row(&db.clickhouse_as(user), id).await,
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
        let db = TempDb::new().await;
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
    // was sent again after a failed transaction, and `bb_store_chain_seconds{step}` observes each step that ran,
    // the failed transaction included. Source of truth: the rows counted by ClickHouse, and the attempts the test
    // made.
    #[tokio::test]
    async fn metrics_count_acknowledged_rows() {
        let db = TempDb::new().await;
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
        assert_eq!(value("bb_store_chain_seconds_count{step=\"postgres\"}"), 2);
        for step in [
            "relays",
            "events",
            "sightings",
            "id_index",
            "tags",
            "sessions",
        ] {
            assert_eq!(
                value(&format!("bb_store_chain_seconds_count{{step=\"{step}\"}}")),
                1,
                "{step}"
            );
        }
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
        let db = TempDb::new().await;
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
                "INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd', 1)"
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
                pos: Change::Set(42),
                pinned: Change::Keep,
                wanted: Vec::new(),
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
    pub(super) async fn waiting(db: &TempDb) -> i32 {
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

    // Property: session ids come in blocks of 1,000 from the sequence and two processes never get the same id.
    // Source of truth: the sequence session_id, read by the test.
    #[tokio::test]
    async fn session_ids_never_repeat() {
        let db = TempDb::new().await;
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
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::EventId;
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, EPOCH_MIN, Inputs, Item};
    use bigbrotr_store::dedupe::Map;
    use bigbrotr_store::pg::rows::wanted;
    use bigbrotr_store::testkit::Manual;
    use bigbrotr_store::writer::{Cold, ColdBytes, Hot, Writer};
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, TestRunner};

    use super::*;

    // The v0.3 chain (#619): hosts and checks in step 1 and 3, by_time and by_author beside the other locators,
    // samples beside the final rows, and the repeated rows of an epoch in its transaction.

    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_store::pg::rows::marked_day::{self as marks, Locator as Loc};
    use bigbrotr_store::writer::{CheckKind, CheckRow, Claim, Refused, SampleOutcome, SampleRow};

    /// The steps of the v0.3 chain, by the table each one inserts into, in order; `batch` is the transaction.
    const V03_STEPS: [&str; 12] = [
        "hosts",
        "relays",
        "events",
        "sightings",
        "checks",
        "id_index",
        "tags",
        "by_time",
        "by_author",
        "sessions",
        "samples",
        "batch",
    ];

    /// The tables of the v0.3 chain in ClickHouse.
    const V03_TABLES: [&str; 11] = [
        "hosts",
        "relays",
        "events",
        "sightings",
        "checks",
        "id_index",
        "tags",
        "by_time",
        "by_author",
        "sessions",
        "samples",
    ];

    /// The host of each relay, from the registry.
    async fn hosts_of(db: &TempDb, relays: &[RelayId]) -> Vec<u32> {
        let mut out = Vec::new();
        for r in relays {
            let host: i32 = db
                .postgres()
                .query_one(
                    "SELECT host FROM relay WHERE id = $1",
                    &[&i32::try_from(r.0).unwrap()],
                )
                .await
                .unwrap()
                .get(0);
            out.push(u32::try_from(host).unwrap());
        }
        out
    }

    /// A `live` row of collect for `relay` on `host`.
    fn collect_check(host: u32, relay: RelayId, at_ms: i64) -> CheckRow {
        let mut c = CheckRow::new(CheckKind::Live, host, relay.0, at_ms, CheckStatus::Ok);
        c.method = 128;
        c.events = Some(3);
        c.last_at_ms = Some(at_ms + 999);
        c
    }

    fn sample(
        relay: RelayId,
        session: u64,
        e: &Event,
        claim: Claim,
        outcome: SampleOutcome,
    ) -> SampleRow {
        SampleRow {
            relay,
            session: SessionId(session),
            id: e.id,
            created_at: e.created_at,
            kind: e.kind,
            claim,
            outcome,
            asked_at_ms: 1_796_860_600_000,
        }
    }

    /// `walk` with two `checks` rows of collect per relay (the same row twice: a plain `MergeTree` keeps both) and
    /// two samples of each final row.
    fn walk_v03(
        number: u64,
        events: &[Event],
        relays: &[RelayId],
        hosts: &[u32],
        first_session: u64,
    ) -> Epoch {
        let mut epoch = testkit::epoch(number);
        for (i, e) in events.iter().enumerate() {
            for (k, &r) in relays.iter().enumerate() {
                let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
                epoch.push(copy(e, r, recv), Seen::New);
            }
        }
        let t_from = events.iter().map(|e| e.created_at).min().unwrap_or(0);
        let t_to = events.iter().map(|e| e.created_at).max().unwrap_or(0) + 1;
        for (k, (&r, &host)) in relays.iter().zip(hosts).enumerate() {
            let id = first_session + u64::try_from(k).unwrap();
            epoch.push_session(session(id, r, t_from, t_to, Status::Ok));
            epoch
                .push_sample(sample(
                    r,
                    id,
                    &events[0],
                    Claim::Known,
                    SampleOutcome::Served,
                ))
                .unwrap();
            epoch
                .push_sample(sample(
                    r,
                    id,
                    &events[1],
                    Claim::Elsewhere,
                    SampleOutcome::NotCheckable,
                ))
                .unwrap();
            let at = 1_796_860_100_000 + i64::try_from(k).unwrap();
            epoch.push_check(collect_check(host, r, at)).unwrap();
            epoch.push_check(collect_check(host, r, at)).unwrap();
            epoch.push_cursor(CursorMove {
                relay: r,
                stream: Stream::History,
                pos: Change::Set(i64::try_from(t_from).unwrap()),
                pinned: Change::Keep,
                wanted: Vec::new(),
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        epoch
    }

    /// The record of the v0.3 tables: every row after the merge, `checks` row for row (a plain `MergeTree`), the
    /// `batch` rows and the cursors; and the rows of every table before any merge.
    async fn dump_v03(db: &TempDb) -> Vec<(String, Vec<u8>)> {
        let mut out = dump(db).await;
        for (table, sql) in [
            ("hosts", "SELECT * FROM hosts FINAL ORDER BY ALL"),
            ("checks", "SELECT * FROM checks ORDER BY ALL"),
            ("by_time", "SELECT * FROM by_time FINAL ORDER BY ALL"),
            ("by_author", "SELECT * FROM by_author FINAL ORDER BY ALL"),
            ("samples", "SELECT * FROM samples FINAL ORDER BY ALL"),
        ] {
            let text = db
                .clickhouse()
                .query(sql)
                .fetch_bytes("TSV")
                .unwrap()
                .collect()
                .await
                .unwrap();
            out.push((table.to_owned(), text.to_vec()));
        }
        for table in V03_TABLES {
            let n = ch_count(db, &format!("SELECT count() FROM {table}")).await;
            out.push((format!("{table} rows"), n.to_string().into_bytes()));
        }
        out
    }

    // Property: a commit stopped at any step of the v0.3 chain (the right to insert into the table of that step
    // revoked for real, or the `batch` insert refused) acknowledges nothing: no `batch` row, so W does not move, no
    // cursor, no sighting without its body. After the grant, the same epoch leaves the record of a run with no fault,
    // `checks` row for row and every table with the rows of one insert: a step that the engine acknowledged is not
    // sent again. Source of truth: a database that ran the epoch with no fault, and the invariant queries of
    // docs/spec/data.md#write-chain.
    #[tokio::test]
    async fn failure_at_each_step_acknowledges_nothing() {
        let events = synthetic(40);
        let want = {
            let db = TempDb::new().await;
            let relays = relays(&db, 3).await;
            let hosts = hosts_of(&db, &relays).await;
            let ack = db
                .writer()
                .await
                .commit(&walk_v03(1, &events, &relays, &hosts, 1_000))
                .await
                .unwrap();
            assert_eq!(ack.rows, 40 + 40 * 3 + 3 + 3 * 2 + 3 * 2);
            dump_v03(&db).await
        };
        for step in V03_STEPS {
            let db = TempDb::new().await;
            let relays = relays(&db, 3).await;
            let hosts = hosts_of(&db, &relays).await;
            let epoch = walk_v03(1, &events, &relays, &hosts, 1_000);
            let mut w = db.writer().await;
            refuse(&db, step).await;
            assert!(w.commit(&epoch).await.is_err(), "{step}: commit passed");
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM batch").await,
                0,
                "{step}: W moved"
            );
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM cursor").await,
                0,
                "{step}"
            );
            assert_eq!(sightings_without_event(&db).await, 0, "{step}");
            allow(&db, step).await;
            let ack = w.commit(&epoch).await.unwrap();
            assert_eq!((ack.epoch, ack.w_ms), (1, W_MS), "{step}");
            assert_eq!(dump_v03(&db).await, want, "{step}");
        }
    }

    // Property: a sample goes only beside the final row of its session on its relay: none before any row of the
    // session, none beside its open row, none for the session of another relay. A step 4 that fails whole (both
    // tables refused) leaves neither the final row nor a sample, and the retry writes both; a step 4 with one table
    // refused is not acknowledged, and the retry writes the other table's rows once. Source of truth:
    // docs/spec/data.md#samples and the rows read by SQL.
    //
    // Known gap, #1779: with one table refused, the rows of the other table are stored before the retry, and a kill
    // there leaves them. The two arms marked #1779 assert what the writer does now, not a property and not the spec:
    // docs/spec/flow.md#epoch step 4 forbids a sample before its final row, and docs/spec/data.md#samples forbids a
    // final status without its rows. The fix of #1779 changes those two arms.
    #[tokio::test]
    async fn samples_with_final_row() {
        let events = synthetic(4);
        let r = [RelayId(1), RelayId(2)];
        let mut e = testkit::epoch(1);
        let s = |relay| {
            sample(
                relay,
                7,
                &events[0],
                Claim::Announced,
                SampleOutcome::NotServed,
            )
        };
        assert_eq!(
            e.push_sample(s(r[0])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        e.push_session(session(7, r[0], 0, 1, Status::Open));
        assert_eq!(
            e.push_sample(s(r[0])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        e.push_session(session(7, r[0], 0, 1, Status::Ok));
        assert_eq!(
            e.push_sample(s(r[1])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        assert_eq!(e.push_sample(s(r[0])), Ok(()));

        let finals = "SELECT count() FROM sessions WHERE status != 'open'";
        for refused in [&["sessions", "samples"][..], &["samples"], &["sessions"]] {
            let db = TempDb::new().await;
            let relays = relays(&db, 2).await;
            let hosts = hosts_of(&db, &relays).await;
            let epoch = walk_v03(1, &events, &relays, &hosts, 1_000);
            let mut w = db.writer().await;
            for t in refused {
                db.revoke_insert(t).await;
            }
            assert!(w.commit(&epoch).await.is_err(), "{refused:?}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
            let (rows, samples) = (
                ch_count(&db, finals).await,
                ch_count(&db, "SELECT count() FROM samples").await,
            );
            match refused {
                ["sessions", "samples"] => assert_eq!((rows, samples), (0, 0)),
                // #1779, known gap, not the spec: final rows without their samples.
                ["samples"] => assert_eq!((rows, samples), (2, 0)),
                // #1779, known gap, not the spec: samples without their final rows.
                _ => assert_eq!((rows, samples), (0, 4)),
            }
            for t in refused {
                db.grant_insert(t).await;
            }
            w.commit(&epoch).await.unwrap();
            assert_eq!(ch_count(&db, finals).await, 2, "{refused:?}");
            assert_eq!(
                ch_count(&db, "SELECT count() FROM samples").await,
                4,
                "{refused:?}"
            );
        }
    }

    /// The day `d` of the seal times of `locators_cover_every_body`: 2026-12-01 plus `d` days, at noon.
    fn seal_of(d: u8) -> i64 {
        1_796_126_400_000 + i64::from(d) * 86_400_000
    }

    #[derive(Clone, Debug)]
    struct Cover {
        /// Indexes into the pool; an index already stored comes back as a richer row of a stored id.
        events: Vec<usize>,
        day: u8,
        /// The step whose right is revoked for the first commit.
        fault: Option<usize>,
        /// A locator pushed above 300 parts in one partition before the commit.
        parts: Option<usize>,
    }

    fn cover() -> impl Strategy<Value = Cover> {
        (
            prop::collection::vec(0..POOL, 1..12),
            0..6u8,
            prop::option::weighted(0.3, 0..V03_STEPS.len()),
            prop::option::weighted(0.05, 0..4usize),
        )
            .prop_map(|(events, day, fault, parts)| Cover {
                events,
                day,
                fault,
                parts,
            })
    }

    const LOCATORS: [Loc; 4] = [Loc::IdIndex, Loc::Tags, Loc::ByTime, Loc::ByAuthor];

    /// Stops the merges of `table` and gives it 301 parts in one partition, one per insert block.
    async fn above_300_parts(db: &TempDb, table: Loc) {
        let ch = db.clickhouse();
        let table = table.as_str();
        ch.query(&format!("SYSTEM STOP MERGES {table}"))
            .execute()
            .await
            .unwrap();
        let columns = match table {
            "id_index" => "'zzzzzzzz', number, 1, 'zzzz'",
            "tags" => "'z', toString(number), number, 1, 'zzzz', 'zzzz', 1",
            "by_time" => "1, number, 'zzzzzzzz', 'zzzz'",
            _ => "'zzzzzzzz', number, 1, 'zzzzzzzz'",
        };
        ch.query(&format!(
            "INSERT INTO {table} SELECT {columns} FROM numbers(301) SETTINGS max_block_size = 1, \
             max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0"
        ))
        .execute()
        .await
        .unwrap();
    }

    // Property: over 200 random epochs (new bodies and richer rows of stored ids, on 6 insert days, a right revoked at
    // a random step, a locator now and then above 300 parts in a partition), each skipped locator insert has its
    // insert day in `marked_day`, and outside the marked days of a locator every `events` row has its row there:
    // `events LEFT ANTI JOIN by_time` (and `by_author`, `id_index`) is empty. Source of truth: the rows read by SQL and
    // the locator rules of docs/spec/data.md#locators (every body row, a richer one included).
    #[test]
    fn locators_cover_every_body() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // Lean bodies first: the second copy of an id is its full, richer row.
        let pool = synthetic(POOL);
        let db = rt.block_on(TempDb::new());
        let relays = rt.block_on(relays(&db, 2));
        let mut w = rt.block_on(db.writer());
        let mut stored: HashMap<usize, u16> = HashMap::new();
        let mut runner = TestRunner::deterministic();
        let strategy = cover();
        let (mut skips, mut richer) = (0, 0);
        for number in 1..=200u64 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("epoch {number}: {c:?}");
            let mut epoch = testkit::epoch(number);
            let sealed = seal_of(c.day);
            for &i in &c.events {
                let e = &pool[i];
                match stored.get(&i) {
                    Some(&ins) => {
                        epoch.push_stored(copy_at(e, relays[0], Level::Full), ins);
                        richer += 1;
                    }
                    None => epoch.push(copy_at(e, relays[1], Level::Lean), Seen::New),
                }
            }
            testkit::seal(&mut epoch, sealed, sealed - 1_000);
            rt.block_on(async {
                if let Some(p) = c.parts {
                    above_300_parts(&db, LOCATORS[p]).await;
                }
                let before = marks::list(db.postgres()).await.unwrap().len();
                // A refused step with no row to send, or a locator skipped above 300 parts, does not fail.
                let mut acked = false;
                if let Some(f) = c.fault {
                    refuse(&db, V03_STEPS[f]).await;
                    acked = w.commit(&epoch).await.is_ok();
                    allow(&db, V03_STEPS[f]).await;
                }
                if !acked {
                    w.commit(&epoch)
                        .await
                        .unwrap_or_else(|e| panic!("{at}: {e}"));
                }
                if let Some(p) = c.parts {
                    let after = marks::list(db.postgres()).await.unwrap().len();
                    skips += after - before;
                    db.clickhouse()
                        .query(&format!("SYSTEM START MERGES {}", LOCATORS[p].as_str()))
                        .execute()
                        .await
                        .unwrap();
                }
            });
            let ins = u16::try_from(sealed.div_euclid(86_400_000)).unwrap();
            for &i in &c.events {
                stored.entry(i).or_insert(ins);
            }
        }
        assert!(
            skips > 0 && richer > 0,
            "no skip or no richer row: {skips} {richer}"
        );
        rt.block_on(async {
            // The prefixes as FixedString, the type of the locator column: a JOIN key of FixedString and String is
            // compared as String, and that cast drops the trailing zero bytes, so an id whose 8th byte is 0 would
            // never match its own row (#1775). The pool holds such ids, so the join is checked on them.
            let zero_end = ch_count(
                &db,
                "SELECT count() FROM events WHERE reinterpretAsUInt8(substring(id, 8, 1)) = 0",
            )
            .await;
            assert!(zero_end > 0, "no id8 that ends in a zero byte");
            let marked = marks::list(db.postgres()).await.unwrap();
            let (id8, pk8) = (
                "toFixedString(substring(e.id, 1, 8), 8)",
                "toFixedString(substring(e.pubkey, 1, 8), 8)",
            );
            for (table, on) in [
                (
                    Loc::IdIndex,
                    format!("l.id8 = {id8} AND l.created_at = e.created_at"),
                ),
                (
                    Loc::ByTime,
                    format!("l.kind = e.kind AND l.created_at = e.created_at AND l.id8 = {id8}"),
                ),
                (
                    Loc::ByAuthor,
                    format!("l.pk8 = {pk8} AND l.created_at = e.created_at AND l.id8 = {id8}"),
                ),
            ] {
                let days: Vec<i32> = marked
                    .iter()
                    .filter(|m| m.tbl == table)
                    .map(|m| m.ins)
                    .collect();
                let missing: Vec<(u16, u64)> = db
                    .clickhouse()
                    .query(&format!(
                        "SELECT e.ins, count() FROM events AS e LEFT ANTI JOIN {} AS l ON {on} \
                         WHERE NOT has(CAST(? AS Array(Int32)), toInt32(e.ins)) GROUP BY e.ins",
                        table.as_str()
                    ))
                    .bind(days)
                    .fetch_all()
                    .await
                    .unwrap();
                assert_eq!(missing, [], "{}", table.as_str());
            }
        });
    }

    // Property: an epoch whose `events` or `sightings` insert failed and was sent again adds every row of that table to
    // `repeats.rows` of its partition, in the transaction of W; a body of a stored id adds 1; a failed transaction adds
    // nothing, and a step that the engine acknowledged adds nothing. Source of truth: docs/spec/data.md#compaction and
    // the partitions of the rows the test sent, computed here from `created_at`.
    #[tokio::test]
    async fn repeats_counted() {
        async fn repeats(db: &TempDb) -> Vec<(String, i32, i64)> {
            db.postgres()
                .query(
                    "SELECT tbl, part, rows FROM repeats ORDER BY tbl, part",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2)))
                .collect()
        }
        // 20 events of 2023-11 and 10 of 2023-12.
        let mut events = synthetic(30);
        for (e, at) in events.iter_mut().skip(20).zip(1_702_000_000..) {
            e.created_at = at;
            e.id = e.computed_id();
        }
        for (table, rows) in [("events", [20, 10]), ("sightings", [40, 20])] {
            let db = TempDb::new().await;
            let relays = relays(&db, 2).await;
            let epoch = walk_of(testkit::epoch(1), &events, &relays, 1_000, known_copy);
            let mut w = db.writer().await;
            db.revoke_insert(table).await;
            assert!(w.commit(&epoch).await.is_err());
            db.grant_insert(table).await;
            db.refuse_insert_postgres("batch").await;
            assert!(w.commit(&epoch).await.is_err());
            assert_eq!(
                repeats(&db).await,
                [],
                "{table}: a failed transaction added"
            );
            db.allow_insert_postgres("batch").await;
            w.commit(&epoch).await.unwrap();
            assert_eq!(
                repeats(&db).await,
                [
                    (table.to_owned(), 202_311, rows[0]),
                    (table.to_owned(), 202_312, rows[1])
                ],
                "{table}"
            );
        }
        // No fault: nothing repeats. A richer body of a stored id: 1 in its partition.
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let mut w = db.writer().await;
        let e = &events[0];
        let mut first = testkit::epoch(1);
        first.push(copy_at(e, relays[0], Level::Lean), Seen::New);
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();
        assert_eq!(repeats(&db).await, []);
        let mut second = testkit::epoch(2);
        second.push_stored(copy_at(e, relays[0], Level::Full), SEAL_DAY);
        testkit::seal(&mut second, SEAL_MS, W_MS);
        w.commit(&second).await.unwrap();
        assert_eq!(repeats(&db).await, [("events".to_owned(), 202_311, 1)]);
    }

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
            vec![
                Item::Session(live, Change::Keep),
                Item::Watermark(START + 500),
            ],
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

    /// The events that the epochs of `announced_needs_known_id` take their copies and announcements from: small
    /// enough that most announcements cite an id of an earlier epoch.
    const ANNOUNCE_POOL: usize = 300;

    #[derive(Clone, Debug)]
    struct Announce {
        /// `(event, relay)`: a copy that `relay` served.
        copies: Vec<(usize, usize)>,
        /// `(event, relay, auth)`: an id that `relay` announced in a NIP-77 set.
        announced: Vec<(usize, usize, bool)>,
        fault: Option<usize>,
    }

    fn announce() -> impl Strategy<Value = Announce> {
        (
            prop::collection::vec((0..ANNOUNCE_POOL, 0..3usize), 0..12),
            prop::collection::vec((0..ANNOUNCE_POOL, 0..3usize, any::<bool>()), 0..12),
            prop::option::weighted(0.9, 0..STEPS.len()),
        )
            .prop_map(|(copies, announced, fault)| Announce {
                copies,
                announced,
                fault,
            })
    }

    /// What the record must hold after the epochs of `announced_needs_known_id`.
    #[derive(Default)]
    struct Model {
        /// `(id, relay, method)` of every announcement written through a `KnownId`.
        neg: HashSet<(String, u32, String)>,
        /// The announcements of ids that the map did not know: no row.
        unknown: usize,
        number: u64,
    }

    // Property: a `neg` sighting is written only through a `KnownId` that the dedupe map gave: the `neg` and
    // `neg_auth` rows of the record are exactly the announcements of ids the map knew, by the access of the session,
    // and an id the map did not know leaves no row. Over 200 random epochs with a failure at a random step or none,
    // each retried, `sightings_without_event` stays 0 after every failed and every acknowledged commit, also when an
    // id is announced in the epoch that brings its body. Source of truth: the anti-join of data.md#write-chain run by
    // ClickHouse, and the announcements the test made.
    #[test]
    fn announced_needs_known_id() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = synthetic(ANNOUNCE_POOL);
        let db = rt.block_on(TempDb::new());
        let relays = rt.block_on(relays(&db, 3));
        let writer = RefCell::new(rt.block_on(db.writer()));
        let map = RefCell::new(Map::new());
        let model = RefCell::new(Model::default());
        let cases = std::env::var_os("PROPTEST_CASES").map_or(200, |_| Config::default().cases);
        let mut runner = TestRunner::new(Config {
            cases,
            ..Config::default()
        });
        runner
            .run(&announce(), |c| {
                let (mut w, mut map, mut m) =
                    (writer.borrow_mut(), map.borrow_mut(), model.borrow_mut());
                m.number += 1;
                let n = m.number;
                let mut epoch = testkit::epoch(n);
                for &(i, r) in &c.copies {
                    let a = copy(&pool[i], relays[r], 1_796_860_000_000);
                    let seen = map.enter(&a, n);
                    epoch.push(a, seen);
                }
                for &(i, r, auth) in &c.announced {
                    let Some(id) = map.known_id(&pool[i].id) else {
                        m.unknown += 1;
                        continue;
                    };
                    let (access, method) = if auth {
                        (Access::Auth, "neg_auth")
                    } else {
                        (Access::Anon, "neg")
                    };
                    epoch.push_announced(id, relays[r], access, 1_796_860_000_000);
                    m.neg.insert((
                        hex::encode_upper(pool[i].id.0),
                        relays[r].0,
                        method.to_owned(),
                    ));
                }
                testkit::seal(&mut epoch, SEAL_MS, W_MS);
                rt.block_on(async {
                    if let Some(f) = c.fault {
                        refuse(&db, STEPS[f]).await;
                        let failed = w.commit(&epoch).await;
                        assert_eq!(sightings_without_event(&db).await, 0, "{c:?}: {failed:?}");
                        allow(&db, STEPS[f]).await;
                    }
                    w.commit(&epoch).await.unwrap();
                    assert_eq!(sightings_without_event(&db).await, 0, "{c:?}");
                });
                map.confirm(n);
                Ok(())
            })
            .unwrap();
        let m = model.borrow();
        assert_eq!(m.number, u64::from(cases), "every case ran one epoch");
        assert!(m.unknown > 0 && !m.neg.is_empty(), "both paths ran");
        let rows: HashSet<(String, u32, String)> = rt
            .block_on(
                db.clickhouse()
                    .query(
                        "SELECT hex(id), relay, toString(method) FROM sightings FINAL \
                         WHERE method IN ('neg', 'neg_auth')",
                    )
                    .fetch_all::<(String, u32, String)>(),
            )
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(rows, m.neg);
    }

    /// The `batch` rows, the cursors `(relay, stream, pos, pinned)` and the `wanted` keys `(id, relay)` of `db`.
    type Coordination = (
        i64,
        Vec<(i32, String, Option<i64>, Option<i64>)>,
        Vec<(Vec<u8>, i32)>,
    );

    async fn coordination(db: &TempDb) -> Coordination {
        let pg = db.postgres();
        let batch = pg_count(db, "SELECT count(*) FROM batch").await;
        let cursors = pg
            .query(
                "SELECT relay, stream, pos, pinned FROM cursor ORDER BY relay, stream",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        let wanted = pg
            .query("SELECT id, relay FROM wanted ORDER BY id, relay", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        (batch, cursors, wanted)
    }

    fn live(relay: RelayId, pinned: Change, wanted: Vec<EventId>) -> CursorMove {
        CursorMove {
            relay,
            stream: Stream::Live,
            pos: Change::Keep,
            pinned,
            wanted,
        }
    }

    // Property: an epoch with one history `pos`, one `pinned` set, one `pinned` cleared and 3 `wanted` keys commits
    // all of them with its `batch` row, and deletes only the `(id, relay)` keys it lists. A backend killed with
    // `pg_terminate_backend` inside the transaction, while it waits at its cursor writes or at its `wanted` delete,
    // leaves none of them, and the retry commits all. The same epoch sent again after its acknowledgement, and an
    // epoch whose COMMIT answer was lost, write nothing a second time: a `wanted` key announced again after them stays.
    // Source of truth: the `batch`, `cursor` and `wanted` rows read by SQL, against the values the test moved.
    #[tokio::test]
    async fn cursor_moves_in_one_transaction() {
        for held in ["cursor", "wanted"] {
            let db = TempDb::new().await;
            let r = relays(&db, 3).await;
            let key = |r: RelayId| i32::try_from(r.0).unwrap();
            let ids: Vec<EventId> = synthetic(4).iter().map(|e| e.id).collect();
            let mut w = db.writer().await;
            let mut first = testkit::epoch(1);
            first.push_cursor(live(r[2], Change::Set(1_000), Vec::new()));
            testkit::seal(&mut first, SEAL_MS, W_MS);
            w.commit(&first).await.unwrap();
            let at = std::time::SystemTime::UNIX_EPOCH;
            for (relay, wanted) in [
                (r[0], vec![ids[0].0, ids[1].0, ids[3].0]),
                (r[1], vec![ids[0].0, ids[2].0]),
            ] {
                wanted::insert(db.postgres(), key(relay), at, &wanted)
                    .await
                    .unwrap();
            }
            let before = coordination(&db).await;

            let mut second = testkit::epoch(2);
            second.push_cursor(CursorMove {
                wanted: vec![ids[0], ids[1]],
                ..history(r[0], 1_700_000_000)
            });
            second.push_cursor(live(r[1], Change::Set(2_000), vec![ids[2]]));
            // A second move of the same cursor that changes nothing keeps the first.
            second.push_cursor(live(r[1], Change::Keep, vec![ids[2]]));
            second.push_cursor(live(r[2], Change::Clear, Vec::new()));
            testkit::seal(&mut second, SEAL_MS, W_MS);

            db.postgres()
                .batch_execute(&format!("BEGIN; LOCK TABLE {held} IN EXCLUSIVE MODE"))
                .await
                .unwrap();
            let mut killed = false;
            let result = {
                let commit = w.commit(&second);
                tokio::pin!(commit);
                loop {
                    tokio::select! {
                        r = &mut commit => break r,
                        pid = super::pg::waiting(&db), if !killed => {
                            db.postgres().execute("SELECT pg_terminate_backend($1)", &[&pid]).await.unwrap();
                            killed = true;
                        }
                    }
                }
            };
            db.postgres().batch_execute("ROLLBACK").await.unwrap();
            assert!(killed && result.is_err(), "{held}: {result:?}");
            assert_eq!(coordination(&db).await, before, "{held}");

            w.commit(&second).await.unwrap();
            let moved = (
                2,
                vec![
                    (key(r[0]), "history".to_owned(), Some(1_700_000_000), None),
                    (key(r[1]), "live".to_owned(), None, Some(2_000)),
                    (key(r[2]), "live".to_owned(), None, None),
                ],
                vec![
                    (ids[0].0.to_vec(), key(r[1])),
                    (ids[3].0.to_vec(), key(r[0])),
                ],
            );
            let mut want = moved.clone();
            want.2.sort();
            assert_eq!(coordination(&db).await, want, "{held}");

            // Sent again after its acknowledgement: a key announced again in between stays.
            wanted::insert(db.postgres(), key(r[0]), at, &[ids[0].0])
                .await
                .unwrap();
            want.2.push((ids[0].0.to_vec(), key(r[0])));
            want.2.sort();
            w.commit(&second).await.unwrap();
            assert_eq!(coordination(&db).await, want, "{held}: sent twice");

            // A lost COMMIT answer: the transaction committed while the writer stopped waiting for it.
            let mut third = testkit::epoch(3);
            third.push_cursor(live(r[1], Change::Clear, Vec::new()));
            third.push_cursor(CursorMove {
                wanted: vec![ids[3]],
                ..history(r[0], 1_690_000_000)
            });
            testkit::seal(&mut third, SEAL_MS, W_MS);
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
            tokio::select! {
                r = w.commit(&third) => panic!("COMMIT answered while held: {r:?}"),
                _ = super::pg::waiting(&db) => {}
            }
            db.postgres()
                .batch_execute("SELECT pg_advisory_unlock(7)")
                .await
                .unwrap();
            // The id is announced again once the held transaction deleted its row.
            wanted::insert(db.postgres(), key(r[0]), at, &[ids[3].0])
                .await
                .unwrap();
            assert_eq!(w.commit(&third).await.unwrap().epoch, 3);
            want.0 = 3;
            want.1[0].2 = Some(1_690_000_000);
            want.1[1].3 = None;
            assert_eq!(coordination(&db).await, want, "{held}: lost answer");
        }
    }

    /// The step of the clocks `Ticking` and `Gated`: an epoch transaction reads the clock at its start and before each
    /// `wanted` statement after its first, so the second read is past its 1.5 s: each transaction sends the one
    /// statement that it sends whatever the time, the first 500 keys it holds, whatever the speed of the engine.
    const TICK_MS: i64 = 2_000;
    // `Gated::release` counts on a tick of one epoch length.
    const _: () = assert!(EPOCH_MIN.as_secs() == 2);

    /// A clock of the chain whose every read is `TICK_MS` after the one before, and whose deadlines have passed.
    struct Ticking(std::sync::atomic::AtomicI64);

    impl Ticking {
        fn inputs() -> Inputs {
            Inputs {
                clock: Arc::new(Ticking(std::sync::atomic::AtomicI64::new(SEAL_MS))),
                ..Inputs::default()
            }
        }
    }

    impl bigbrotr_store::chain::Clock for Ticking {
        fn now_ms(&self) -> i64 {
            self.0
                .fetch_add(TICK_MS, std::sync::atomic::Ordering::SeqCst)
                + TICK_MS
        }

        fn until(&self, _: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(std::future::ready(()))
        }
    }

    /// The ids of the `wanted` rows of `relay`, by SQL, in id order.
    async fn wanted_ids(db: &TempDb, relay: RelayId) -> Vec<EventId> {
        db.postgres()
            .query(
                "SELECT id FROM wanted WHERE relay = $1 ORDER BY id",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| EventId(r.get::<_, Vec<u8>>(0).try_into().unwrap()))
            .collect()
    }

    /// `n` ids in byte order, each a SHA-256 as an event id is.
    fn hashed_ids(n: u32) -> Vec<EventId> {
        let mut ids: Vec<EventId> = (0..n)
            .map(|i| EventId(Sha256::digest(i.to_be_bytes()).into()))
            .collect();
        ids.sort_unstable();
        ids
    }

    // Property: an epoch transaction sends no `wanted` statement after its first once it has used its time, and the
    // keys it did not reach go in the next epoch transactions, before their own and oldest first: of 1,200 keys of relay a, the first
    // transaction deletes the first 500 in key order, an empty epoch the next 500, and an epoch with 5 keys of relay b
    // the last 200 and those 5. No row of a key that no epoch named leaves. The same epoch sent again after its ack
    // deletes nothing more and leaves the waiting keys as they are. Each transaction is past its 1.5 s when it would
    // send its first statement, as on a slow engine, and still sends it. Source of truth: the `wanted` rows by SQL;
    // the clock gives each transaction one statement of 500 keys (`Ticking`); docs/spec/flow.md#epoch, step 5.
    #[tokio::test]
    async fn wanted_keys_wait_for_the_next_epochs() {
        let db = TempDb::new().await;
        let r = relays(&db, 2).await;
        let (a, b) = (r[0], r[1]);
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let at = std::time::SystemTime::UNIX_EPOCH;
        let ids = hashed_ids(1_210);
        let raw = |ids: &[EventId]| ids.iter().map(|i| i.0).collect::<Vec<_>>();
        wanted::insert(db.postgres(), key(a), at, &raw(&ids[..1_210]))
            .await
            .unwrap();
        wanted::insert(db.postgres(), key(b), at, &raw(&ids[..10]))
            .await
            .unwrap();
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        let epoch = |n: u64, relay: RelayId, wanted: &[EventId]| {
            let mut e = testkit::epoch(n);
            e.push_cursor(CursorMove {
                wanted: wanted.to_vec(),
                ..history(relay, 1_700_000_000 - n)
            });
            testkit::seal(&mut e, SEAL_MS, W_MS);
            e
        };

        // Given from the last: the transaction deletes in key order.
        let mut asked = ids[..1_200].to_vec();
        asked.reverse();
        w.commit(&epoch(1, a, &asked)).await.unwrap();
        assert_eq!(w.wanted_left(), 700);
        assert_eq!(wanted_ids(&db, a).await, ids[500..1_210]);
        let second = epoch(2, a, &[]);
        w.commit(&second).await.unwrap();
        assert_eq!(wanted_ids(&db, a).await, ids[1_000..1_210]);
        w.commit(&second).await.unwrap();
        assert_eq!(w.wanted_left(), 200);
        assert_eq!(wanted_ids(&db, a).await, ids[1_000..1_210]);
        w.commit(&epoch(3, b, &ids[..5])).await.unwrap();
        assert_eq!(w.wanted_left(), 0);
        assert_eq!(wanted_ids(&db, a).await, ids[1_200..1_210]);
        assert_eq!(wanted_ids(&db, b).await, ids[5..10]);
    }

    // Property: a chain whose producer closes ends with the epochs of its cold and held rows and does not wait for the
    // `wanted` keys that no transaction reached, so a backlog of keys does not hold a stop: of 1,200 keys, its one
    // transaction deletes the first 500, and the rows of the other 700 stay. Source of truth: the `wanted` rows by
    // SQL; docs/spec/flow.md#epoch, step 5 ("A crash or a stop does not wait for them").
    #[tokio::test]
    async fn stop_leaves_the_waiting_rows() {
        let db = TempDb::new().await;
        let a = relays(&db, 1).await[0];
        let ids = hashed_ids(1_200);
        let raw: Vec<[u8; 32]> = ids.iter().map(|i| i.0).collect();
        wanted::insert(
            db.postgres(),
            i32::try_from(a.0).unwrap(),
            std::time::SystemTime::UNIX_EPOCH,
            &raw,
        )
        .await
        .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, _) = tokio::sync::watch::channel(None);
        // No deadline passes: the close alone makes the epoch due, so one transaction runs.
        let w = db.writer().await.with_inputs(Inputs {
            clock: Arc::new(Gated {
                now: std::sync::atomic::AtomicI64::new(SEAL_MS),
                released: tokio::sync::watch::Sender::new(0),
            }),
            ..Inputs::default()
        });
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks));
        tx.send(Item::Cursor(CursorMove {
            wanted: ids.clone(),
            ..history(a, 1_700_000_000)
        }))
        .await
        .unwrap();
        drop(tx);
        chain.await.unwrap().unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(wanted_ids(&db, a).await, ids[500..]);
    }

    /// The clock of `Ticking`, whose deadlines pass only when the test says: `release` lets the open epoch be due.
    /// `TICK_MS` is `EPOCH_MIN`, so a read after a release asks a deadline that it does not pass.
    struct Gated {
        now: std::sync::atomic::AtomicI64,
        released: tokio::sync::watch::Sender<i64>,
    }

    impl Gated {
        /// Every deadline that the chain asked before this call passes, and none that it asks after: a deadline is
        /// `EPOCH_MIN` after a read of the clock, at most the time now before this call and at least one tick later
        /// after it.
        fn release(&self) {
            let epoch = i64::try_from(EPOCH_MIN.as_millis()).unwrap();
            self.released
                .send_replace(self.now.load(std::sync::atomic::Ordering::SeqCst) + epoch);
        }
    }

    impl bigbrotr_store::chain::Clock for Gated {
        fn now_ms(&self) -> i64 {
            self.now
                .fetch_add(TICK_MS, std::sync::atomic::Ordering::SeqCst)
                + TICK_MS
        }

        fn until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            let mut released = self.released.subscribe();
            Box::pin(async move {
                let _ = released.wait_for(|&r| r >= at_ms).await;
            })
        }
    }

    /// `n` ids in byte order: the 4 bytes of each number of `from..to`, big-endian, then zeros. No `wanted` row has
    /// them unless the test writes one.
    fn counted_ids(from: u32, to: u32) -> Vec<EventId> {
        (from..to)
            .map(|n| {
                let mut id = [0; 32];
                id[..4].copy_from_slice(&n.to_be_bytes());
                EventId(id)
            })
            .collect()
    }

    // Property: at most 1,000,000 `wanted` keys wait in the writer, as many as one buffer of an epoch holds, and the
    // keys dropped past them are the newest, by the epoch that brought them and not by their bytes. Epoch 1 has
    // 1,000,400 keys (A): its transaction deletes the first 500, and 999,900 wait. Epoch 2 has 700 keys (B) whose ids
    // sort before every id of A: its transaction deletes the next 500 of A, 1,000,000 keys wait, and the 100 dropped
    // are of B, so the next transaction deletes the next 500 of A, the oldest that wait. A writer that dropped the
    // oldest keys, or those with the highest ids, would leave rows of A[1,000..1,010] there. The rows of the dropped
    // keys stay. Source of truth: the count of the waiting keys (`Writer::wanted_left`) and the `wanted` rows by SQL;
    // docs/spec/flow.md#wanted-delete.
    #[tokio::test]
    async fn wanted_keys_past_the_limit_are_dropped() {
        let db = TempDb::new().await;
        let a = relays(&db, 1).await[0];
        let ids = counted_ids(0, 1_001_100);
        let (b_keys, a_keys) = ids.split_at(700);
        // Rows of the last 10 keys of B, which are dropped, and of A[..10], A[500..510] and A[1,000..1,010]: the first
        // 10 keys of each of the three transactions.
        let rows: Vec<[u8; 32]> = [
            &b_keys[690..],
            &a_keys[..10],
            &a_keys[500..510],
            &a_keys[1_000..1_010],
        ]
        .concat()
        .iter()
        .map(|i| i.0)
        .collect();
        wanted::insert(
            db.postgres(),
            i32::try_from(a.0).unwrap(),
            std::time::SystemTime::UNIX_EPOCH,
            &rows,
        )
        .await
        .unwrap();
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        let epoch = |n: u64, wanted: &[EventId]| {
            let mut e = testkit::epoch(n);
            if !wanted.is_empty() {
                e.push_cursor(CursorMove {
                    wanted: wanted.to_vec(),
                    ..history(a, 1_700_000_000 - n)
                });
            }
            testkit::seal(&mut e, SEAL_MS, W_MS);
            e
        };
        w.commit(&epoch(1, a_keys)).await.unwrap();
        assert_eq!(w.wanted_left(), 999_900);
        assert_eq!(
            wanted_ids(&db, a).await,
            [&b_keys[690..], &a_keys[500..510], &a_keys[1_000..1_010]].concat()
        );
        w.commit(&epoch(2, b_keys)).await.unwrap();
        assert_eq!(w.wanted_left(), 1_000_000);
        assert_eq!(
            wanted_ids(&db, a).await,
            [&b_keys[690..], &a_keys[1_000..1_010]].concat()
        );
        w.commit(&epoch(3, &[])).await.unwrap();
        assert_eq!(w.wanted_left(), 999_500);
        assert_eq!(wanted_ids(&db, a).await, b_keys[690..]);
    }

    // Property: a stop does not wait for the `wanted` keys that wait in the writer, also when 1,000,000 of them wait:
    // the first epoch has 1,005,000 keys, so 1,000,000 wait after it. The chain then takes a watermark, and at the
    // close of the producer it commits one more epoch, with that watermark, and returns. Each transaction deletes 500
    // keys (`Gated`, as `Ticking`), so a chain that took no row while 1,000,000 keys wait would need one more epoch
    // before it took the watermark, and here, with no deadline passed, it would commit none. Source of truth: the
    // `batch` rows by SQL and the last `Ack`; docs/spec/flow.md#wanted-delete ("a stop never waits for a key") and
    // the 30 s of docs/spec/collect.md#start-stop-crash.
    #[tokio::test]
    async fn stop_with_a_million_keys_waiting() {
        let db = TempDb::new().await;
        let a = relays(&db, 1).await[0];
        let clock = Arc::new(Gated {
            now: std::sync::atomic::AtomicI64::new(SEAL_MS),
            released: tokio::sync::watch::Sender::new(0),
        });
        let w = db.writer().await.with_inputs(Inputs {
            clock: clock.clone(),
            ..Inputs::default()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks_tx, mut acks) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks_tx));
        tx.send(Item::Cursor(CursorMove {
            wanted: counted_ids(0, 1_005_000),
            ..history(a, 1_700_000_000)
        }))
        .await
        .unwrap();
        // The chain has taken the cursor: the epoch that it opened holds it.
        while tx.capacity() < tx.max_capacity() {
            tokio::task::yield_now().await;
        }
        clock.release();
        acks.wait_for(|a| a.is_some_and(|a: Ack| a.epoch == 1))
            .await
            .unwrap();
        // The chain takes the watermark while 1,000,000 keys wait; the deadline only ends a test that hangs.
        tx.send(Item::Watermark(W_MS)).await.unwrap();
        let taken = async {
            while tx.capacity() < tx.max_capacity() {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(300), taken)
            .await
            .expect("no row taken while keys wait");
        drop(tx);
        chain.await.unwrap().unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 2);
        let last = acks.borrow().unwrap();
        assert_eq!((last.epoch, last.w_ms), (2, W_MS));
    }

    /// A PostgreSQL of the test's own: the image of the `postgres` service of compose.yaml, with the `shared_buffers`
    /// of that service in deploy/staging/compose.override.yaml, and its `mem_limit` from `limit` on. `Drop` removes the
    /// container.
    struct Share {
        name: String,
        /// The admin URL, with no database.
        url: String,
        /// The `mem_limit` of staging, in bytes.
        memory: u64,
    }

    impl Share {
        fn start() -> Share {
            let service = |file: &str| {
                let text =
                    std::fs::read_to_string(format!("{}/../../{file}", env!("CARGO_MANIFEST_DIR")))
                        .unwrap();
                let block = text.split("\n  postgres:\n").nth(1).unwrap().to_owned();
                block.split("\n\n").next().unwrap().to_owned()
            };
            let dev = service("compose.yaml");
            let staging = service("deploy/staging/compose.override.yaml");
            let value = |block: &str, key: &str| {
                block
                    .lines()
                    .find_map(|l| l.trim().strip_prefix(key))
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            let image = value(&dev, "image:");
            let memory = value(&staging, "mem_limit:");
            let buffers = staging
                .split("shared_buffers=")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_owned();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let name = format!("t_share_{}_{nanos}", std::process::id());
            let docker = |args: &[&str]| {
                let out = std::process::Command::new("docker")
                    .args(args)
                    .output()
                    .unwrap();
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).trim().to_owned(),
                )
            };
            let (ran, _) = docker(&[
                "run",
                "-d",
                "--name",
                &name,
                "-p",
                "127.0.0.1::5432",
                "-e",
                "POSTGRES_USER=bigbrotr",
                "-e",
                "POSTGRES_PASSWORD=bigbrotr",
                &image,
                "postgres",
                "-c",
                &format!("shared_buffers={buffers}"),
            ]);
            let mut share = Share {
                url: String::new(),
                name,
                memory: memory.parse().unwrap(),
            };
            assert!(ran, "docker run {}", share.name);
            let (_, port) = docker(&["port", &share.name, "5432/tcp"]);
            // Ready when the server takes TCP connections: the first server of the image listens on its socket only.
            // Each probe is a docker command, so the loop needs no pause; the deadline only ends a hang.
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            while !docker(&[
                "exec",
                &share.name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-p",
                "5432",
                "-U",
                "bigbrotr",
            ])
            .0
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{} not ready",
                    share.name
                );
            }
            share.url = format!("postgres://bigbrotr:bigbrotr@{port}/postgres");
            share
        }

        /// The plans that auto_explain logged of the statements whose text starts with `text`, from the log of the
        /// container, once at least `n` are there. The log of a statement comes after its answer, so the read waits
        /// for them; the deadline only ends a hang.
        fn plans(&self, text: &str, n: usize) -> Vec<String> {
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            loop {
                let out = std::process::Command::new("docker")
                    .args(["logs", &self.name])
                    .output()
                    .unwrap();
                assert!(out.status.success(), "logs of {}", self.name);
                // The server logs on stderr; an entry starts with its time, and its next lines start with a tab.
                let log = String::from_utf8_lossy(&out.stderr).into_owned();
                let mut entries: Vec<String> = Vec::new();
                for line in log.lines() {
                    match entries.last_mut() {
                        Some(entry) if line.starts_with('\t') => {
                            entry.push('\n');
                            entry.push_str(line);
                        }
                        _ => entries.push(line.to_owned()),
                    }
                }
                let query = format!("Query Text: {text}");
                let plans: Vec<String> = entries
                    .into_iter()
                    .filter(|e| e.contains(" plan:") && e.contains(&query))
                    .collect();
                if plans.len() >= n {
                    return plans;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{} plans of {text}",
                    plans.len()
                );
            }
        }

        /// Sets the `mem_limit` of staging on the running container, with swap as Compose gives it (as much again).
        /// Before it the server loads the rows of a test with no limit: a bulk load and an index build fill the cgroup
        /// with dirty pages faster than a busy disk writes them, and at the limit the kernel killed the server in the
        /// index build, 42 MB of anonymous memory (measured on this host in a full run of these tests). Call it after a
        /// `CHECKPOINT`: the pages it leaves are clean, and the kernel drops them to fit the limit.
        fn limit(&self) {
            let out = std::process::Command::new("docker")
                .args([
                    "update",
                    "--memory",
                    &self.memory.to_string(),
                    "--memory-swap",
                    &(2 * self.memory).to_string(),
                    &self.name,
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            // The limit that the server runs under, as its cgroup reads it: the kernel rounds it down to a page.
            let max = std::process::Command::new("docker")
                .args(["exec", &self.name, "cat", "/sys/fs/cgroup/memory.max"])
                .output()
                .unwrap();
            let max: u64 = String::from_utf8_lossy(&max.stdout).trim().parse().unwrap();
            assert!(max <= self.memory && self.memory - max < 65_536, "{max}");
        }

        /// `oom_kill` of `memory.events` in the cgroup of the container, as the container reads its own.
        fn oom_kill(&self) -> u64 {
            let out = std::process::Command::new("docker")
                .args(["exec", &self.name, "cat", "/sys/fs/cgroup/memory.events"])
                .output()
                .unwrap();
            assert!(out.status.success(), "memory.events of {}", self.name);
            String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .find_map(|l| l.strip_prefix("oom_kill "))
                .unwrap()
                .parse()
                .unwrap()
        }
    }

    impl Drop for Share {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", "-v", &self.name])
                .output();
        }
    }

    /// The keys `(id, relay)` of the `wanted` rows of the share test: `n` gives the SHA-256 of its 4 bytes, on the
    /// relay `n % 6`.
    fn share_key(n: u32, relays: &[RelayId]) -> (RelayId, EventId) {
        (
            relays[usize::try_from(n % 6).unwrap()],
            EventId(Sha256::digest(n.to_be_bytes()).into()),
        )
    }

    /// How many of `keys` have a `wanted` row, by SQL.
    async fn wanted_of(db: &TempDb, keys: &[(RelayId, EventId)]) -> i64 {
        let ids: Vec<&[u8]> = keys.iter().map(|k| &k.1.0[..]).collect();
        let relays: Vec<i32> = keys.iter().map(|k| i32::try_from(k.0.0).unwrap()).collect();
        db.postgres()
            .query_one(
                "SELECT count(*) FROM wanted w JOIN unnest($1::bytea[], $2::integer[]) AS k(id, relay) \
                 ON w.id = k.id AND w.relay = k.relay",
                &[&ids, &relays],
            )
            .await
            .unwrap()
            .get(0)
    }

    // Property: on a PostgreSQL with the memory limit and the `shared_buffers` of staging and 5,000,000 `wanted` rows
    // in random key order, an epoch with 1,000,000 `wanted` keys, as many as one buffer of an epoch holds, commits at
    // its first attempt. Its transaction sends one `wanted` statement, of the first 500 keys in its order (the clock
    // `Ticking` is past the 1.5 s after it), and PostgreSQL runs it by the primary key of `wanted`: an index lookup per
    // key, no scan of the table and no hash (the plan that auto_explain logs). Those 500 rows go and no other; the next
    // epoch deletes the next 500 the same way. The kernel kills no process of that server: `oom_kill` stays 0 in its
    // cgroup. No time is judged here: the time of a statement on that share is measured outside the gate (#1782, its
    // PR). Source of truth: the `wanted` rows by SQL, the plans in the log of the server, `memory.events` of the
    // cgroup; #1782 (at this limit three backends were killed, each in one delete of the keys of an epoch, planned as a
    // hash of the whole table); docs/spec/flow.md#wanted-delete.
    #[tokio::test]
    async fn wanted_delete_inside_the_staging_share() {
        let share = Share::start();
        let db = TempDb::on_postgres(&share.url).await;
        let r = relays(&db, 6).await;
        let relays: Vec<i32> = r.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
        // A table in arrival order, as collect fills it: the rows first, then the primary key, which PostgreSQL builds
        // by one sort (an insert in random key order through the index takes minutes at 32 MB of buffers).
        db.postgres()
            .batch_execute("SET session_replication_role = replica; ALTER TABLE wanted DROP CONSTRAINT wanted_pkey")
            .await
            .unwrap();
        db.postgres()
            .execute(
                "INSERT INTO wanted (id, relay, at) \
                 SELECT sha256(int4send(n)), ($1::integer[])[n % 6 + 1], now() FROM generate_series(0, 4999999) AS n",
                &[&relays],
            )
            .await
            .unwrap();
        db.postgres()
            .batch_execute(
                "SET session_replication_role = DEFAULT; \
                 ALTER TABLE wanted ADD CONSTRAINT wanted_pkey PRIMARY KEY (id, relay)",
            )
            .await
            .unwrap();
        // VACUUM runs in no transaction, so in a statement of its own.
        db.postgres()
            .batch_execute("VACUUM ANALYZE wanted")
            .await
            .unwrap();
        // The sessions opened after this, the writer's, log the plan of each statement. Then the limit of staging.
        let name: String = db
            .postgres()
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        for set in [
            "session_preload_libraries = auto_explain",
            "auto_explain.log_min_duration = 0",
            "auto_explain.log_parameter_max_length = 0",
        ] {
            db.postgres()
                .batch_execute(&format!("ALTER DATABASE \"{name}\" SET {set}"))
                .await
                .unwrap();
        }
        db.postgres().batch_execute("CHECKPOINT").await.unwrap();
        share.limit();
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM wanted").await,
            5_000_000
        );

        // The order of the transaction: by relay, then by id.
        let mut keys: Vec<(RelayId, EventId)> = (0..1_000_000).map(|n| share_key(n, &r)).collect();
        keys.sort_unstable();
        let mut by_relay: BTreeMap<RelayId, Vec<EventId>> = BTreeMap::new();
        for &(relay, id) in &keys {
            by_relay.entry(relay).or_default().push(id);
        }
        let mut epoch = testkit::epoch(1);
        for (relay, wanted) in by_relay {
            epoch.push_cursor(CursorMove {
                wanted,
                ..history(relay, 1_700_000_000)
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        w.commit(&epoch).await.unwrap();
        assert_eq!(w.wanted_left(), 999_500);
        assert_eq!(wanted_of(&db, &keys[..500]).await, 0);
        assert_eq!(wanted_of(&db, &keys[500..1_500]).await, 1_000);
        let mut next = testkit::epoch(2);
        testkit::seal(&mut next, SEAL_MS, W_MS);
        w.commit(&next).await.unwrap();
        assert_eq!(w.wanted_left(), 999_000);
        assert_eq!(wanted_of(&db, &keys[500..1_000]).await, 0);
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM wanted").await,
            4_999_000
        );

        let plans = share.plans("DELETE FROM wanted", 2);
        assert_eq!(plans.len(), 2, "{plans:#?}");
        for plan in &plans {
            // The keys of the statement: the rows of `unnest`, which the planner counts from the array it got.
            let keys = plan.lines().find(|l| l.contains("Function Scan on d "));
            assert!(keys.is_some_and(|l| l.contains(" rows=500 ")), "{plan}");
            assert!(
                plan.contains("Index Scan using wanted_pkey on wanted"),
                "{plan}"
            );
            assert!(
                !plan.contains("Seq Scan") && !plan.contains("Hash"),
                "{plan}"
            );
        }
        assert_eq!(share.oom_kill(), 0);
    }

    // Property: the moves of one cursor in one epoch merge per column, and a `pos` clear writes NULL. A live `pos`
    // change (a set or a clear) and a `pinned` clear of one relay commit both, in either order; a move that changes
    // only `pinned` keeps `pos`; of two changes of one column the later one is written, also a set after a clear; a
    // clear of a relay with no cursor row writes a row with no position. Then doctor finds no cursor beyond the
    // acknowledged data. Source of truth: the `cursor` rows read by SQL, against the values the test moved
    // (docs/spec/flow.md#epoch, step 5: "a `pos` change and a `pinned` change of one cursor in one epoch both commit; of
    // two changes of one column, the later one is written"); the invariants of `bigbrotr doctor` (lane store-ops).
    #[tokio::test]
    async fn cursor_move_to_null() {
        let db = TempDb::new().await;
        let r = relays(&db, 7).await;
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let mut w = db.writer().await;
        let at = |relay, pos, pinned| CursorMove {
            pos,
            ..live(relay, pinned, Vec::new())
        };
        let mut first = testkit::epoch(1);
        for &relay in &r[..6] {
            first.push_cursor(at(relay, Change::Set(1_000), Change::Set(500)));
        }
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();

        let mut second = testkit::epoch(2);
        // A `pos` clear, then a `pinned` clear; and the other order.
        second.push_cursor(at(r[0], Change::Clear, Change::Keep));
        second.push_cursor(at(r[0], Change::Keep, Change::Clear));
        second.push_cursor(at(r[1], Change::Keep, Change::Clear));
        second.push_cursor(at(r[1], Change::Clear, Change::Keep));
        // A `pos` set, then a `pinned` clear; and the other order.
        second.push_cursor(at(r[2], Change::Set(2_000), Change::Keep));
        second.push_cursor(at(r[2], Change::Keep, Change::Clear));
        second.push_cursor(at(r[3], Change::Keep, Change::Clear));
        second.push_cursor(at(r[3], Change::Set(2_000), Change::Keep));
        // Only `pinned` moves.
        second.push_cursor(at(r[4], Change::Keep, Change::Set(800)));
        // A clear, then a set of `pos`.
        second.push_cursor(at(r[5], Change::Clear, Change::Keep));
        second.push_cursor(at(r[5], Change::Set(3_000), Change::Keep));
        // No row yet.
        second.push_cursor(at(r[6], Change::Clear, Change::Keep));
        testkit::seal(&mut second, SEAL_MS, W_MS);
        w.commit(&second).await.unwrap();

        let (_, cursors, _) = coordination(&db).await;
        let row = |relay, pos, pinned| (key(relay), "live".to_owned(), pos, pinned);
        assert_eq!(
            cursors,
            vec![
                row(r[0], None, None),
                row(r[1], None, None),
                row(r[2], Some(2_000), None),
                row(r[3], Some(2_000), None),
                row(r[4], Some(1_000), Some(800)),
                row(r[5], Some(3_000), Some(500)),
                row(r[6], None, None),
            ]
        );
        let invariants = invariants(&db).await;
        assert!(
            invariants.contains(&("cursors_beyond_acknowledged", 0)),
            "{invariants:?}"
        );
    }

    /// 2026-12-10 00:00:00 UTC: the clock of the cold tests, so 2026-12 and 2026-11 are the hot months.
    const CLOCK0: i64 = 1_796_860_800_000;
    /// The receive time of the first row of a cold test.
    const RECV0: i64 = CLOCK0 - 3_600_000;
    /// The quota of one relay (docs/spec/flow.md#path, step 6).
    const RELAY_QUOTA: u64 = 32_000_000;

    /// The first second of each month, a partition number of the events DDL; a second inside each overflow
    /// partition. Source of truth: ClickHouse.
    async fn month_starts(db: &TempDb, months: &[u32]) -> Vec<u64> {
        let starts: Vec<u64> = db
            .clickhouse()
            .query(
                "SELECT arrayMap(m -> multiIf(m = 0, 1500000000, m = 1, 2300000000, \
                 toUInt64(toUnixTimestamp(makeDateTime(intDiv(m, 100), m % 100, 1, 0, 0, 0, 'UTC')))), ?)",
            )
            .bind(months)
            .fetch_one()
            .await
            .unwrap();
        starts
    }

    /// Every partition of `events` and `sightings`: the two overflow partitions, then each month of 2020 to 2039
    /// (docs/spec/data.md#partitions).
    fn all_months() -> Vec<u32> {
        let months: Vec<u32> = [0, 1]
            .into_iter()
            .chain((2020..2040).flat_map(|y| (1..=12).map(move |m| y * 100 + m)))
            .collect();
        assert_eq!(months.len(), 242);
        months
    }

    /// An event `n` of the month that starts at `start`, with `size` bytes of content and one `t` tag; its id is the
    /// id of that content.
    fn month_event(base: &Event, start: u64, n: usize, size: usize) -> Event {
        let mut e = base.clone();
        e.created_at = start + u64::try_from(n % 86_400).unwrap();
        e.content = format!("{n:08} {}", "x".repeat(size));
        e.tags = vec![vec!["t".to_owned(), "cold".to_owned()]];
        e.id = e.computed_id();
        e
    }

    fn id_hex(e: &Event) -> String {
        hex::encode_upper(e.id.0)
    }

    /// The ids of the sightings of `relay` in the record.
    async fn present(db: &TempDb, relay: RelayId) -> HashSet<String> {
        db.clickhouse()
            .query("SELECT DISTINCT hex(id) FROM sightings WHERE relay = ?")
            .bind(relay.0)
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    /// The `pinned` time of the live cursor of `relay`.
    async fn pinned_of(db: &TempDb, relay: RelayId) -> Option<i64> {
        db.postgres()
            .query_opt(
                "SELECT pinned FROM cursor WHERE relay = $1 AND stream = 'live'",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .and_then(|r| r.get(0))
    }

    /// The partitions of the `events` parts that are new since `seen`. With merges stopped, an INSERT of one
    /// partition makes one part.
    async fn new_parts(db: &TempDb, seen: &mut HashSet<String>) -> BTreeSet<String> {
        let parts: Vec<(String, String)> = db
            .clickhouse()
            .query(
                "SELECT name, partition_id FROM system.parts WHERE database = currentDatabase() \
                 AND table = 'events'",
            )
            .fetch_all()
            .await
            .unwrap();
        parts
            .into_iter()
            .filter(|(name, _)| seen.insert(name.clone()))
            .map(|(_, partition)| partition)
            .collect()
    }

    /// The session row and status of `id`, by SQL.
    async fn status_of(db: &TempDb, id: u64) -> (String, i64) {
        db.clickhouse()
            .query(
                "SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL WHERE id = ?",
            )
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    /// A chain on the engines, with the clock, the epoch length and the hot months of the test.
    struct Run {
        tx: tokio::sync::mpsc::Sender<bigbrotr_store::chain::Item>,
        acks: tokio::sync::watch::Receiver<Option<Ack>>,
        clock: Manual,
        deadline: tokio::sync::watch::Receiver<Option<i64>>,
        cold: tokio::sync::watch::Receiver<ColdBytes>,
        length: tokio::sync::watch::Sender<Duration>,
        /// `Writer::chain_running` of the chain's writer; a test takes it to drop it.
        running: Option<tokio::sync::watch::Receiver<Option<std::time::SystemTime>>>,
        chain: tokio::task::JoinHandle<Result<(), bigbrotr_store::Error>>,
        last: u64,
        registry: prometheus_client::registry::Registry,
    }

    impl Run {
        async fn start(db: &TempDb, clock_ms: i64, cold_quota: u64) -> Run {
            Run::start_hot(db, clock_ms, cold_quota, Hot::History(BTreeSet::new())).await
        }

        /// `start` with the hot months `hot`.
        async fn start_hot(db: &TempDb, clock_ms: i64, cold_quota: u64, hot: Hot) -> Run {
            let clock = Manual::new(clock_ms);
            let (length, epoch) = tokio::sync::watch::channel(EPOCH_MIN);
            let (_hot, hot) = tokio::sync::watch::channel(hot);
            let mut registry = prometheus_client::registry::Registry::default();
            let metrics = bigbrotr_store::metrics::register(&mut registry);
            let w = db.writer().await.with_metrics(metrics).with_inputs(Inputs {
                epoch,
                hot,
                cold_quota,
                clock: Arc::new(clock.clone()),
            });
            let cold = w.cold();
            let running = Some(w.chain_running());
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            let (acks_tx, acks) = tokio::sync::watch::channel(None);
            let last =
                u64::try_from(pg_count(db, "SELECT coalesce(max(epoch), 0) FROM batch").await)
                    .unwrap();
            let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks_tx));
            Run {
                tx,
                acks,
                deadline: clock.deadline(),
                clock,
                cold,
                length,
                running,
                chain,
                last,
                registry,
            }
        }

        /// The value of the gauge `name` of the writer's registry.
        fn gauge(&self, name: &str) -> u64 {
            let mut text = String::new();
            prometheus_client::encoding::text::encode(&mut text, &self.registry).unwrap();
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{name} "))?.parse().ok())
                .unwrap_or_else(|| panic!("{name}: {text}"))
        }

        async fn send(&self, item: bigbrotr_store::chain::Item) {
            self.tx.send(item).await.unwrap();
        }

        /// Waits until the chain has taken every item sent: it takes each one whole when it receives it, and the
        /// test runtime has one thread.
        async fn settle(&self) {
            while self.tx.capacity() < self.tx.max_capacity() {
                tokio::task::yield_now().await;
            }
        }

        /// The time at which the open epoch is due, as the chain asks its clock.
        async fn deadline(&mut self) -> i64 {
            self.settle().await;
            let due = *self.deadline.wait_for(Option::is_some).await.unwrap();
            due.unwrap()
        }

        /// Sets the clock to `at`, at or after the deadline of the open epoch, and waits for its acknowledgement.
        async fn epoch_at(&mut self, at: i64) -> Ack {
            let due = self.deadline().await;
            assert!(at >= due, "{at} before the deadline {due}");
            self.clock.set(at);
            let want = self.last + 1;
            let ack = *self
                .acks
                .wait_for(|a| a.is_some_and(|a| a.epoch >= want))
                .await
                .unwrap();
            let ack = ack.unwrap();
            assert_eq!(ack.epoch, want);
            self.last = want;
            ack
        }

        async fn epoch(&mut self) -> Ack {
            let due = self.deadline().await;
            self.epoch_at(due).await
        }

        /// The clean stop: the chain writes every cold and held row, then returns.
        async fn stop(self) {
            drop(self.tx);
            self.chain.await.unwrap().unwrap();
        }

        /// The unclean stop: whatever the chain holds is lost.
        async fn crash(self) {
            self.chain.abort();
            let _ = self.chain.await;
        }
    }

    /// The time of `ms` on the clock of the chain.
    fn time_of(ms: i64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
    }

    /// Holds `batch` on the test's connection until its `COMMIT`: an epoch transaction waits at its `batch` row, and a
    /// read of the table goes on.
    async fn hold_batch(db: &TempDb) {
        db.postgres()
            .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
            .await
            .unwrap();
    }

    /// The pid of a backend other than `not` that waits for the lock on `batch`: an epoch transaction that the hold
    /// stopped.
    async fn batch_waiter(db: &TempDb, not: Option<i32>) -> i32 {
        let wait = async {
            loop {
                let rows = db
                    .postgres()
                    .query(
                        "SELECT pid FROM pg_locks WHERE relation = 'batch'::regclass AND NOT granted",
                        &[],
                    )
                    .await
                    .unwrap();
                if let Some(pid) = rows.iter().map(|r| r.get(0)).find(|p| Some(*p) != not) {
                    return pid;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(600), wait)
            .await
            .unwrap_or_else(|_| panic!("no epoch transaction waits for batch in 600 s"))
    }

    async fn batch_rows(db: &TempDb, epoch: u64) -> i64 {
        pg_count(
            db,
            &format!("SELECT count(*) FROM batch WHERE epoch = {epoch}"),
        )
        .await
    }

    /// Waits for the ack of epoch `want`.
    async fn ack_of(run: &mut Run, want: u64) -> Ack {
        let ack = *run
            .acks
            .wait_for(|a| a.is_some_and(|a| a.epoch >= want))
            .await
            .unwrap();
        let ack = ack.unwrap();
        assert_eq!(ack.epoch, want);
        run.last = want;
        ack
    }

    // Property: over 50 epochs, `Writer::chain_running` is the seal time of the epoch from its take until its
    // acknowledgement, and `None` after each acknowledgement and while the chain is idle; a receiver woken at each
    // change sees exactly that sequence. The test holds `batch` in each epoch, so the chain is in flight for certain
    // while the value is read. Source of truth: the clock the test sets, the acknowledgement channel and the `batch`
    // rows read by SQL, and docs/spec/flow.md#governor ("publishes the time at which the chain took the epoch in
    // flight (none after the acknowledgement)").
    #[tokio::test]
    async fn running_follows_the_chain() {
        let db = TempDb::new().await;
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut running = run.running.take().unwrap();
        let mut woken = running.clone();
        let changes = tokio::spawn(async move {
            let mut seen = Vec::new();
            while woken.changed().await.is_ok() {
                seen.push(*woken.borrow_and_update());
            }
            seen
        });
        let mut taken = Vec::new();
        for _ in 0..50 {
            let want = run.last + 1;
            assert_eq!(*running.borrow(), None, "idle before epoch {want}");
            assert_eq!(batch_rows(&db, want).await, 0);
            hold_batch(&db).await;
            let due = run.deadline().await;
            run.clock.set(due);
            let value =
                *tokio::time::timeout(Duration::from_secs(600), running.wait_for(Option::is_some))
                    .await
                    .unwrap_or_else(|_| panic!("no take in 600 s"))
                    .unwrap();
            assert_eq!(value, Some(time_of(due)), "epoch {want}");
            batch_waiter(&db, None).await;
            assert_eq!(batch_rows(&db, want).await, 0);
            assert!(run.acks.borrow().is_none_or(|a| a.epoch < want));
            assert_eq!(*running.borrow(), Some(time_of(due)), "epoch {want}");
            db.postgres().batch_execute("COMMIT").await.unwrap();
            ack_of(&mut run, want).await;
            assert_eq!(*running.borrow(), None, "at the ack of epoch {want}");
            assert_eq!(batch_rows(&db, want).await, 1);
            taken.push(time_of(due));
        }
        // The clean stop commits one more epoch, sealed at the clock of the last one.
        taken.push(time_of(run.clock.now()));
        let last = run.last + 1;
        run.stop().await;
        assert_eq!(batch_rows(&db, last).await, 1);
        let want: Vec<_> = taken.into_iter().flat_map(|t| [Some(t), None]).collect();
        assert_eq!(changes.await.unwrap(), want);
    }

    // Property: an epoch whose transaction fails and is sent again keeps the time of its first take, also after the
    // clock passed the next deadline; a receiver made during the hold reads that time; with every receiver dropped,
    // the chain acknowledges the epoch and the next one. Source of truth: the clock the test sets, the cancel of the
    // waiting transaction by PostgreSQL (a new backend waits after it), the acknowledgement channel and the `batch`
    // rows read by SQL.
    #[tokio::test]
    async fn running_keeps_the_first_take() {
        let db = TempDb::new().await;
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let running = run.running.take().unwrap();
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        let first = batch_waiter(&db, None).await;
        assert_eq!(*running.borrow(), Some(time_of(due)));

        run.clock.set(due + 10_000);
        let cancelled: bool = db
            .postgres()
            .query_one("SELECT pg_cancel_backend($1)", &[&first])
            .await
            .unwrap()
            .get(0);
        assert!(cancelled);
        // The writer opens a new connection after a failed transaction: a second backend waits.
        batch_waiter(&db, Some(first)).await;
        assert_eq!(batch_rows(&db, run.last + 1).await, 0);
        assert_eq!(*running.borrow(), Some(time_of(due)), "sent again");
        let late = running.clone();
        assert_eq!(*late.borrow(), Some(time_of(due)), "made during the hold");

        drop((running, late));
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let want = run.last + 1;
        ack_of(&mut run, want).await;
        // The clock is past the next deadline, so the next epoch goes at once.
        ack_of(&mut run, want + 1).await;
        assert_eq!(batch_rows(&db, want).await, 1);
        assert_eq!(batch_rows(&db, want + 1).await, 1);
        run.stop().await;
    }

    /// The permit of a copy of `e` from `pool`, of its received size (docs/spec/flow.md#permits, item 1), and the
    /// size.
    fn received(pool: &Pool, e: &Event) -> (Permit, u64) {
        let len = u64::try_from(e.to_json().len()).unwrap();
        (pool.try_take(PoolKind::Live, len).unwrap(), len)
    }

    // chain::copy_permits_return_at_ack. Property: the chain keeps the permit of each copy, shrunk to the bytes of its
    // rows, until the epoch that writes the rows is acknowledged: the pool stays taken while that epoch waits at its
    // `batch` row, also after a try of it that PostgreSQL cancels, and gives the bytes back with its acknowledgement. A
    // new copy keeps more than its content and less than its received size; a known copy keeps 48 B, its sighting row.
    // A copy that comes while the epoch is in flight keeps its permit until the acknowledgement of the next epoch. A
    // cold copy outside the hold moves its bytes to the cold total and gives its permit back as the chain takes it.
    // Source of truth: `Pool::in_use` of the pool of the permits, the `batch` rows by SQL, the received sizes and the
    // contents, docs/spec/flow.md#permits (item 2: "about 48 B for a known copy ... the whole row for a new body until
    // its epoch is confirmed") and docs/spec/flow.md#cold-quota. Hostile: a cancelled try of the epoch. Race: copies
    // sent while the epoch is in flight. Restricted: a known copy, which keeps only its sighting; a cold copy, which
    // keeps none.
    #[tokio::test]
    async fn copy_permits_return_at_ack() {
        let db = TempDb::new().await;
        let r = relays(&db, 2).await;
        // 2026-12 is hot at the clock of the test, 2021-01 is cold.
        let starts = month_starts(&db, &[202_612, 202_101]).await;
        let base = synthetic(1).remove(0);
        let pool = Pool::new(1 << 30, 0, 0);
        let in_use = || pool.in_use(PoolKind::Live);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut sent = 0;
        // Sends a new copy of a hot event of `relay` and returns the bytes its permit keeps.
        let mut hot = async |run: &mut Run, relay: RelayId| {
            let e = month_event(&base, starts[0], sent, 2_000);
            sent += 1;
            let before = in_use();
            let (p, len) = received(&pool, &e);
            run.send(Item::Copy(known_copy(&e, relay, RECV0), Seen::New, p))
                .await;
            run.settle().await;
            let kept = in_use() - before;
            let content = u64::try_from(e.content.len()).unwrap();
            assert!(kept > content && kept < len, "{kept} B of {len} B");
            (e, kept)
        };

        let (first, mut a) = hot(&mut run, r[0]).await;
        // Restricted: the copy of another relay, known by the map, keeps its sighting row only.
        let (p, _) = received(&pool, &first);
        run.send(Item::Copy(
            known_copy(&first, r[1], RECV0),
            Seen::Known { sig8: None },
            p,
        ))
        .await;
        run.settle().await;
        assert_eq!(in_use(), a + 48);
        a += 48;
        for _ in 0..3 {
            a += hot(&mut run, r[0]).await.1;
        }
        // Restricted: a cold copy outside the hold gives its bytes to the cold total.
        let e = month_event(&base, starts[1], 0, 2_000);
        let (p, _) = received(&pool, &e);
        run.send(Item::Copy(known_copy(&e, r[1], RECV0), Seen::New, p))
            .await;
        run.settle().await;
        assert_eq!(in_use(), a);
        let cold = run.cold.borrow().clone();
        assert!(cold.total > 2_000 && !cold.hold, "{cold:?}");

        // The epoch waits at its `batch` row: its permits stay taken.
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        let first_try = batch_waiter(&db, None).await;
        assert_eq!(in_use(), a);
        // Race: two copies while it is in flight go into the next epoch, with their permits.
        let mut b = 0;
        for _ in 0..2 {
            b += hot(&mut run, r[1]).await.1;
        }
        assert_eq!(in_use(), a + b);
        // Hostile: PostgreSQL cancels the try; the writer sends the epoch again, and the permits stay.
        let cancelled: bool = db
            .postgres()
            .query_one("SELECT pg_cancel_backend($1)", &[&first_try])
            .await
            .unwrap()
            .get(0);
        assert!(cancelled);
        batch_waiter(&db, Some(first_try)).await;
        let want = run.last + 1;
        assert_eq!(batch_rows(&db, want).await, 0);
        assert_eq!(in_use(), a + b);
        db.postgres().batch_execute("COMMIT").await.unwrap();
        ack_of(&mut run, want).await;
        assert_eq!(batch_rows(&db, want).await, 1);
        assert_eq!(in_use(), b, "the epoch acknowledged");
        run.epoch().await;
        assert_eq!(in_use(), 0, "the next epoch acknowledged");
        run.stop().await;
        assert_eq!(in_use(), 0);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM events FINAL").await,
            u64::try_from(sent + 1).unwrap()
        );
        assert_eq!(
            ch_count(&db, "SELECT count() FROM sightings FINAL").await,
            u64::try_from(sent + 2).unwrap()
        );
        assert_eq!(broken(&db).await, []);
    }

    // Property: a length sent on the governor's channel holds from the next epoch: the open epoch keeps the deadline
    // it opened with, the epoch after it ends that length after its seal, and a value under 2 s gives 2 s. An epoch
    // is not sealed before its deadline: a row sent 1 ms before it is in that epoch. Source of truth: the deadline
    // that the chain asks of its clock, the `sessions` rows read by SQL after each acknowledgement, and
    // docs/spec/flow.md#epoch ("The epoch length").
    #[tokio::test]
    async fn epoch_length_follows_governor() {
        let db = TempDb::new().await;
        let relay = relays(&db, 1).await[0];
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let first = run.deadline().await;
        assert_eq!(first, CLOCK0 + 2_000);
        // (length sent while an epoch is open, the length of the epoch after it)
        let lengths = [
            (6_000, 6_000),
            (500, 2_000),
            (0, 2_000),
            (10_000, 10_000),
            (2_001, 2_001),
        ];
        let mut due = first;
        let mut sent = 2_000;
        for (k, (length, want)) in lengths.into_iter().enumerate() {
            run.length.send_replace(Duration::from_millis(length));
            assert_eq!(run.deadline().await, due, "the open epoch keeps its length");
            run.clock.set(due - 1);
            let id = 900 + u64::try_from(k).unwrap();
            run.send(Item::Session(
                session(id, relay, 0, 1, Status::Ok),
                Change::Keep,
            ))
            .await;
            run.epoch_at(due).await;
            assert_eq!(status_of(&db, id).await.0, "ok");
            let next = run.deadline().await;
            assert_eq!(next - due, want, "length {length} after {sent}");
            due = next;
            sent = length;
        }
        run.stop().await;
    }

    // Property: a locator insert into a table with more than 300 parts in a partition, or past its 2 s deadline
    // under a ClickHouse that delays it, is skipped: the epoch is acknowledged with its other rows, and its
    // PostgreSQL transaction marks (that table, the insert day of the epoch) in `marked_day`, since the seal. A
    // transaction that fails after the skip marks nothing; its retry marks the day once. The writer runs as the user
    // `collect`, with its grants. Source of truth: the parts the test made (one per insert block while merges stop),
    // the table settings of ClickHouse that delay an insert, and the rows read by SQL.
    #[tokio::test]
    async fn locator_skip_marks_day() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator, Mark};
        let sealed = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
        // 301 parts in `tags`, one per insert block.
        let db = TempDb::new().await;
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        ch.query(
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) \
             SELECT 'p', toString(number), number, 1, 'abcd', 'abcd', 1 FROM numbers(301) \
             SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 1, \
             min_insert_block_size_bytes = 0",
        )
        .execute()
        .await
        .unwrap();
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'tags' AND active"
            )
            .await,
            301
        );
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        let mut w = db.writer().await;
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&epoch).await.is_err());
        assert!(marked_day::list(db.postgres()).await.unwrap().is_empty());
        db.allow_insert_postgres("batch").await;
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM tags WHERE name = 't'").await,
            0
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 30);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 30);
        assert_eq!(
            marked_day::list(db.postgres()).await.unwrap(),
            [Mark {
                tbl: Locator::Tags,
                ins: i32::from(SEAL_DAY),
                since: sealed
            }]
        );

        // A slow ClickHouse: each insert into `tags` waits 6 s, past the deadline.
        let db = TempDb::new().await;
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        for i in 0..2 {
            ch.query(&format!(
                "INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd', 1)"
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
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        let ack = db.writer().await.commit(&epoch).await.unwrap();
        assert_eq!(ack.epoch, 1);
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 30);
        assert_eq!(
            marked_day::list(db.postgres()).await.unwrap(),
            [Mark {
                tbl: Locator::Tags,
                ins: i32::from(SEAL_DAY),
                since: sealed
            }]
        );
    }

    // Property: one relay that serves events of 242 months (the two overflow partitions included) fills cold
    // buffers of the 240 months that are not hot: its cold bytes, published at each row, reach 32 MB at the row that
    // crosses it, so a producer that stops there holds at most 32 MB and one row; they are at least the content of its
    // cold rows. No buffer goes out before 300 s; then each epoch writes 4 cold parts, the oldest first, and the
    // relay's `pinned` after each acknowledgement is the receive time of its oldest row not in the record. A crash in
    // the middle of an epoch keeps that `pinned`, and every row missing from the record is received at or after it;
    // the open live session closes there. A restart that serves the relay again from `pinned` leaves each row once
    // and no invariant broken. Source of truth: the rows the test sent, the parts and rows read by SQL, and
    // docs/spec/flow.md#epoch ("Hot and cold months").
    #[tokio::test]
    async fn cold_quota_and_pinned() {
        let db = TempDb::new().await;
        let relay = relays(&db, 1).await[0];
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months = all_months();
        let hot = |m: u32| m == 202_611 || m == 202_612;
        let cold_months: Vec<String> = {
            let mut c: Vec<u32> = months.iter().copied().filter(|&m| !hot(m)).collect();
            c.sort_unstable();
            c.iter().map(u32::to_string).collect()
        };
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        run.send(Item::Session(
            SessionRow {
                method: SessionMethod::Live,
                started_ms: RECV0 - 1_000,
                ..session(1, relay, 0, 0, Status::Open)
            },
            Change::Keep,
        ))
        .await;

        // (event, receive time, month)
        let mut sent: Vec<(Event, i64, u32)> = Vec::new();
        let mut before = 0;
        loop {
            let n = sent.len();
            let e = month_event(&base, starts[n % 242], n, 16_000);
            let recv = RECV0 + i64::try_from(n).unwrap();
            run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                .await;
            sent.push((e, recv, months[n % 242]));
            run.settle().await;
            let now = run.cold.borrow().relays.get(&relay).copied().unwrap_or(0);
            if now >= RELAY_QUOTA {
                break;
            }
            before = now;
        }
        let c = run.cold.borrow().clone();
        assert!(before < RELAY_QUOTA, "{before}");
        let cold: Vec<&(Event, i64, u32)> = sent.iter().filter(|s| !hot(s.2)).collect();
        let content: u64 = cold
            .iter()
            .map(|s| u64::try_from(s.0.content.len()).unwrap())
            .sum();
        let rows = u64::try_from(cold.len()).unwrap();
        assert_eq!(c.total, c.relays[&relay]);
        assert!(
            c.total >= content && c.total <= content + 1_024 * rows,
            "{c:?}"
        );
        assert!(!c.hold);
        let w_ms = sent.last().unwrap().1;
        run.send(Item::Watermark(w_ms)).await;

        let check_pinned = async |db: &TempDb| {
            let present = present(db, relay).await;
            let oldest = sent
                .iter()
                .filter(|s| !present.contains(&id_hex(&s.0)))
                .map(|s| s.1)
                .min();
            assert_eq!(pinned_of(db, relay).await, oldest);
            oldest
        };
        let mut seen = HashSet::new();
        assert!(new_parts(&db, &mut seen).await.is_empty());
        // No buffer is due: the epoch writes the hot months only.
        run.epoch().await;
        let parts = new_parts(&db, &mut seen).await;
        assert!(
            parts.iter().all(|p| p == "202611" || p == "202612"),
            "{parts:?}"
        );
        assert_eq!(check_pinned(&db).await, Some(cold[0].1));
        // 300 s later every buffer is due: 4 parts per epoch, the oldest first (all came at one time: by month).
        let mut at = CLOCK0 + 300_000;
        for k in 0..10 {
            run.epoch_at(at).await;
            let parts: Vec<String> = new_parts(&db, &mut seen).await.into_iter().collect();
            assert_eq!(parts, cold_months[4 * k..4 * k + 4], "epoch {k}");
            check_pinned(&db).await.unwrap();
            at = run.deadline().await;
        }

        // The crash: the next epoch writes its ClickHouse rows, and its transaction is refused until the chain dies.
        let pinned = check_pinned(&db).await.unwrap();
        db.refuse_insert_postgres("batch").await;
        let due = run.deadline().await;
        run.clock.set(due);
        while new_parts(&db, &mut seen).await.is_empty() {}
        run.crash().await;
        db.allow_insert_postgres("batch").await;
        assert_eq!(pinned_of(&db, relay).await, Some(pinned));
        let kept = present(&db, relay).await;
        assert!(kept.len() < sent.len());
        for (e, recv, _) in &sent {
            assert!(
                kept.contains(&id_hex(e)) || *recv >= pinned,
                "row at {recv} lost below pinned {pinned}"
            );
        }
        assert!(pinned < w_ms);
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        assert_eq!(status_of(&db, 1).await, ("interrupted".to_owned(), pinned));

        // The restart serves the relay again from `pinned`; the clean stop writes every cold row.
        let run = Run::start(&db, CLOCK0 + 3_600_000, COLD_QUOTA_MAX).await;
        for (e, recv, _) in sent.iter().filter(|s| s.1 >= pinned) {
            run.send(Item::Copy(known_copy(e, relay, *recv), Seen::New, permit()))
                .await;
        }
        run.send(Item::Watermark(w_ms)).await;
        run.stop().await;
        let n = u64::try_from(sent.len()).unwrap();
        assert_eq!(present(&db, relay).await.len(), sent.len());
        assert_eq!(
            ch_count(&db, "SELECT count() FROM sightings FINAL").await,
            n
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, n);
        assert_eq!(pinned_of(&db, relay).await, None);
        assert_eq!(broken(&db).await, []);
    }

    /// Fails unless the `pinned` times on `Writer::cold()` are, relay by relay, the `pinned` of the live cursor read by
    /// SQL: a relay with none has no entry. Returns them.
    async fn published_is_sql(
        db: &TempDb,
        cold: &tokio::sync::watch::Receiver<ColdBytes>,
        relays: &[RelayId],
    ) -> BTreeMap<RelayId, i64> {
        let published = cold.borrow().pinned.clone();
        let mut sql = BTreeMap::new();
        for &r in relays {
            if let Some(p) = pinned_of(db, r).await {
                sql.insert(r, p);
            }
        }
        assert_eq!(published.into_iter().collect::<BTreeMap<_, _>>(), sql);
        sql
    }

    // Property: the value on `Writer::cold()` holds, for each relay, the `pinned` time of its live cursor by SQL, at
    // every step: two relays whose rows of old months wait in cold buffers (one with an older row that came later),
    // a third with rows of a hot month only (no entry), while an epoch that sets `pinned` is in flight (the old
    // value: its transaction waits), after its acknowledgement (the receive time of the oldest cold row), after the
    // cold rows are written and acknowledged (no entry, `pinned` NULL), across a crash between the cold rows written
    // to ClickHouse and the transaction that clears `pinned` (the old value stays on both), at the open of the next
    // writer (the value that the crash left) and after its clean stop (no entry). The cold bytes of a relay show at
    // once, its `pinned` only with its acknowledged epoch. Source of truth: the `cursor` rows read by SQL, the receive
    // times the test sent, and docs/spec/data.md#postgresql (`pinned`: the oldest receive time not acknowledged of a
    // cold partition).
    #[tokio::test]
    async fn cold_publishes_pinned() {
        let db = TempDb::new().await;
        let r = relays(&db, 3).await;
        let (a, b, c) = (r[0], r[1], r[2]);
        let starts = month_starts(&db, &[202_305, 202_103, 202_612]).await;
        let base = synthetic(1).remove(0);
        let mut n = 0;
        let mut event = |start: u64| {
            n += 1;
            month_event(&base, start, n, 100)
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut sent: Vec<(Event, RelayId)> = Vec::new();
        for (relay, start, recv) in [
            (a, starts[0], RECV0 + 30),
            (a, starts[0], RECV0 + 10),
            (b, starts[1], RECV0 + 20),
            (c, starts[2], RECV0 + 5),
        ] {
            let e = event(start);
            run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                .await;
            sent.push((e, relay));
        }
        run.settle().await;
        let bytes = run.cold.borrow().clone();
        assert_eq!(
            bytes.relays.keys().copied().collect::<BTreeSet<_>>(),
            BTreeSet::from([a, b])
        );
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());

        // The epoch that sets `pinned` is in flight: its transaction waits for `batch`.
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        batch_waiter(&db, None).await;
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let want = run.last + 1;
        ack_of(&mut run, want).await;
        assert_eq!(
            published_is_sql(&db, &run.cold, &r).await,
            BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 20)])
        );
        assert!(present(&db, c).await.contains(&id_hex(&sent[3].0)));
        assert!(present(&db, a).await.is_empty());

        // An older row of b comes later, in another cold month.
        let e = event(starts[0]);
        run.send(Item::Copy(
            known_copy(&e, b, RECV0 + 1),
            Seen::New,
            permit(),
        ))
        .await;
        sent.push((e, b));
        run.epoch().await;
        assert_eq!(
            published_is_sql(&db, &run.cold, &r).await,
            BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 1)])
        );

        // 300 s later the cold rows are written and acknowledged.
        run.epoch_at(CLOCK0 + 300_000).await;
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());
        assert_eq!(run.cold.borrow().total, 0);
        for (e, relay) in &sent {
            assert!(present(&db, *relay).await.contains(&id_hex(e)));
        }

        // The crash: new cold rows of a set `pinned`; the epoch that writes them is refused until the chain dies.
        let e = event(starts[1]);
        run.send(Item::Copy(
            known_copy(&e, a, RECV0 + 40),
            Seen::New,
            permit(),
        ))
        .await;
        run.epoch().await;
        let pinned = BTreeMap::from([(a, RECV0 + 40)]);
        assert_eq!(published_is_sql(&db, &run.cold, &r).await, pinned);
        db.refuse_insert_postgres("batch").await;
        run.clock.set(CLOCK0 + 600_000);
        // A hang guard, no clock in the assertion: the chain writes the cold row in its first try.
        tokio::time::timeout(Duration::from_secs(600), async {
            while !present(&db, a).await.contains(&id_hex(&e)) {}
        })
        .await
        .expect("the cold row of a not written in 600 s");
        let cold = run.cold.clone();
        run.crash().await;
        db.allow_insert_postgres("batch").await;
        assert_eq!(published_is_sql(&db, &cold, &r).await, pinned);

        // The next writer opens with what the crash left; its first epoch clears it.
        let run = Run::start(&db, CLOCK0 + 3_600_000, COLD_QUOTA_MAX).await;
        assert_eq!(published_is_sql(&db, &run.cold, &r).await, pinned);
        let cold = run.cold.clone();
        run.stop().await;
        assert!(published_is_sql(&db, &cold, &r).await.is_empty());
    }

    /// The kinds of the events of `many_months`: a regular kind and each kind of the restricted set, which is
    /// stored at its level like any kind (docs/spec/collect.md#restricted).
    const MONTH_KINDS: [u16; 5] = [1, 4, 78, 1059, 30078];

    /// `n` events, event `i` in partition `months[i % 242]` and of kind `MONTH_KINDS[i % 5]`, with the partition
    /// of each.
    async fn many_months(db: &TempDb, n: usize) -> Vec<(Event, u32)> {
        let months = all_months();
        let starts = month_starts(db, &months).await;
        let base = synthetic(1).remove(0);
        (0..n)
            .map(|i| {
                let mut e = base.clone();
                e.kind = bigbrotr_core::Kind(MONTH_KINDS[i % MONTH_KINDS.len()]);
                (month_event(&e, starts[i % 242], i, 16), months[i % 242])
            })
            .collect()
    }

    /// The rows of `table` FINAL by kind, as `(kind, rows, distinct ids)`.
    async fn by_kind(db: &TempDb, table: &str) -> Vec<(u16, u64, u64)> {
        db.clickhouse()
            .query(&format!(
                "SELECT kind, count(), uniqExact(id) FROM {table} FINAL GROUP BY kind ORDER BY kind"
            ))
            .fetch_all()
            .await
            .unwrap()
    }

    /// `(kind, rows, distinct ids)` of the input: one row per event.
    fn kinds_of(sent: &[(Event, u32)]) -> Vec<(u16, u64, u64)> {
        let mut n: BTreeMap<u16, u64> = BTreeMap::new();
        for (e, _) in sent {
            *n.entry(e.kind.0).or_default() += 1;
        }
        n.into_iter().map(|(k, c)| (k, c, c)).collect()
    }

    /// The hex ids of `table` FINAL, sorted, with each id as often as it has rows.
    async fn ids_of(db: &TempDb, table: &str) -> Vec<String> {
        db.clickhouse()
            .query(&format!("SELECT hex(id) FROM {table} FINAL ORDER BY 1"))
            .fetch_all()
            .await
            .unwrap()
    }

    fn sorted_ids(sent: &[(Event, u32)]) -> Vec<String> {
        let mut ids: Vec<String> = sent.iter().map(|(e, _)| id_hex(e)).collect();
        ids.sort();
        ids
    }

    // Property: one relay that sends, in one epoch, events of more than 100 partitions (101, and 1,000 events over
    // all 242) stops no chain: the epoch is acknowledged at once with W, each event and each sighting is stored once,
    // the restricted kinds among them like any kind, and the next epoch of another relay is acknowledged too.
    // ClickHouse refuses an insert into more than 100 partitions by default (code 252); the partition key holds at
    // most 242. Source of truth: the input list, compared by SQL with the rows FINAL; the partitions of the parts in
    // `system.parts`; docs/spec/data.md#partitions and docs/spec/collect.md#restricted.
    #[tokio::test]
    async fn many_months_in_one_epoch() {
        // A refused epoch is sent again for ever, so without a bound a regression hangs `cargo test` and never turns
        // the gate red. One such epoch took 88 to 95 s on the dev host under load; the bound is far above that.
        const ACK_MAX: Duration = Duration::from_secs(1_800);
        for (n, partitions) in [(101, 101), (1_000, 242)] {
            let db = TempDb::new().await;
            let rs = relays(&db, 2).await;
            let (hostile, other) = (rs[0], rs[1]);
            let sent = many_months(&db, n).await;
            let mut run = Run::start_hot(&db, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
            for (i, (e, _)) in sent.iter().enumerate() {
                let recv = RECV0 + i64::try_from(i).unwrap();
                run.send(Item::Copy(
                    known_copy(e, hostile, recv),
                    Seen::New,
                    permit(),
                ))
                .await;
            }
            let w1 = RECV0 + 10_000;
            run.send(Item::Watermark(w1)).await;
            let ack = tokio::time::timeout(ACK_MAX, run.epoch())
                .await
                .unwrap_or_else(|_| {
                    panic!("{n}: epoch of {partitions} partitions not acknowledged in {ACK_MAX:?}: code 252?")
                });
            assert_eq!((ack.epoch, ack.w_ms), (1, w1), "{n}");
            assert_eq!(
                pg_count(
                    &db,
                    "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch"
                )
                .await,
                w1,
                "{n}"
            );
            for table in ["events", "sightings"] {
                assert_eq!(ids_of(&db, table).await, sorted_ids(&sent), "{n}: {table}");
                assert_eq!(by_kind(&db, table).await, kinds_of(&sent), "{n}: {table}");
                assert_eq!(
                    ch_count(
                        &db,
                        &format!(
                            "SELECT uniqExact(partition_id) FROM system.parts \
                             WHERE database = currentDatabase() AND table = '{table}' AND active"
                        )
                    )
                    .await,
                    partitions,
                    "{n}: {table}"
                );
            }
            assert_eq!(
                ch_count(
                    &db,
                    &format!(
                        "SELECT count() FROM sightings FINAL WHERE relay != {} OR method != 'req'",
                        hostile.0
                    )
                )
                .await,
                0,
                "{n}"
            );
            assert_eq!(
                ch_count(
                    &db,
                    "SELECT count() FROM events FINAL WHERE level != 'full'"
                )
                .await,
                0,
                "{n}"
            );

            // The chain goes on: the next epoch, of another relay, is acknowledged with its W.
            let next = month_event(&sent[0].0, 1_796_000_000, n, 16);
            run.send(Item::Copy(
                known_copy(&next, other, w1 + 1),
                Seen::New,
                permit(),
            ))
            .await;
            run.send(Item::Watermark(w1 + 2)).await;
            let ack = tokio::time::timeout(ACK_MAX, run.epoch())
                .await
                .unwrap_or_else(|_| panic!("{n}: next epoch not acknowledged in {ACK_MAX:?}"));
            assert_eq!((ack.epoch, ack.w_ms), (2, w1 + 2), "{n}");
            assert_eq!(
                ch_count(
                    &db,
                    &format!(
                        "SELECT count() FROM sightings FINAL WHERE relay = {}",
                        other.0
                    )
                )
                .await,
                1,
                "{n}"
            );
            run.stop().await;
            assert_eq!(broken(&db).await, [], "{n}");
        }
    }

    // Property: an epoch of 101 partitions that stops between two of its `events` inserts (one per partition)
    // acknowledges nothing and leaves no sighting without its body; after the restart, the relay serves the same
    // events again and the record holds each event and each sighting once, each body with the insert day of its first
    // row. Source of truth: the input list, compared by SQL with the rows FINAL; the order of the partitions, in
    // which the writer inserts (docs/spec/flow.md#epoch, step 2); docs/spec/data.md#events ("`ins` of a stored id").
    #[tokio::test]
    async fn many_months_stopped_between_partitions() {
        // 2025-01-01 to 2040-01-01: the inserts of the partitions from 202501 on are refused, the ones before them
        // (0, 1, and 2020 to 2024, in the order of the partition numbers) are written.
        const REFUSED: (u64, u64) = (1_735_689_600, 2_208_988_800);
        let db = TempDb::new().await;
        let relay = relays(&db, 1).await[0];
        let sent = many_months(&db, 101).await;
        let written: Vec<(Event, u32)> =
            sent.iter().filter(|(_, m)| *m < 202_501).cloned().collect();
        assert_eq!(written.len(), 2 + 60);
        let add = format!(
            "ALTER TABLE events ADD CONSTRAINT refused CHECK NOT (created_at >= {} AND created_at < {})",
            REFUSED.0, REFUSED.1
        );
        db.clickhouse().query(&add).execute().await.unwrap();
        // The epoch as `chain::run` seals it with every month hot: each copy in the open epoch.
        let epoch = |number: u64, recv0: i64, seal_ms: i64, w_ms: i64| {
            let mut epoch = testkit::epoch(number);
            for (i, (e, _)) in sent.iter().enumerate() {
                let recv = recv0 + i64::try_from(i).unwrap();
                epoch.push(known_copy(e, relay, recv), Seen::New);
            }
            testkit::seal(&mut epoch, seal_ms, w_ms);
            epoch
        };
        let mut w = db.writer().await;
        assert!(w.commit(&epoch(1, RECV0, SEAL_MS, W_MS)).await.is_err());
        drop(w);
        assert_eq!(ids_of(&db, "events").await, sorted_ids(&written));
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
        assert_eq!(sightings_without_event(&db).await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        db.clickhouse()
            .query("ALTER TABLE events DROP CONSTRAINT refused")
            .execute()
            .await
            .unwrap();

        // The restart, a day later: a new writer numbers its first epoch after the last `batch` and `epoch_journal`
        // row (the cut epoch 1 left its journal row), and no W covers the rows, so the relay serves each again.
        let ack = db
            .writer()
            .await
            .commit(&epoch(2, CLOCK0 - 1_000, CLOCK0, CLOCK0))
            .await
            .unwrap();
        assert_eq!((ack.epoch, ack.w_ms), (2, CLOCK0));
        for table in ["events", "sightings"] {
            assert_eq!(ids_of(&db, table).await, sorted_ids(&sent), "{table}");
            assert_eq!(by_kind(&db, table).await, kinds_of(&sent), "{table}");
        }
        let day = SEAL_DAY + 1;
        let ins: Vec<(u16, u64)> = db
            .clickhouse()
            .query("SELECT ins, count() FROM events FINAL GROUP BY ins ORDER BY ins")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            ins,
            [
                (SEAL_DAY, u64::try_from(written.len()).unwrap()),
                (day, u64::try_from(sent.len() - written.len()).unwrap())
            ]
        );
        assert_eq!(
            ch_count(
                &db,
                &format!("SELECT count() FROM sightings FINAL WHERE ins != {day}")
            )
            .await,
            0
        );
        assert_eq!(broken(&db).await, []);
    }

    // chain::cold_total_quota_flushes_at_once. Property: hostile relays that send rows of many old months at once fill
    // the cold buffers up to the total quota, which the total never passes: a row moves its bytes from its permit to
    // the total while they fit, and `hold` is published at the first row that does not fit, which keeps its permit,
    // shrunk to its bytes. The rows sent while the total holds keep their permits and leave the total where it is,
    // also one that would fit once parts went out; so does a `neg` sighting, which has no permit. While it holds, each
    // epoch writes 4 cold parts without the 300 s wait, oldest first, and the permits of the rows of those parts stay
    // taken while it waits at its `batch` row and return with its acknowledgement; the hold ends once the total is
    // below 3/4 of the quota, and then no buffer goes out before its wait, and a row of a part not yet written keeps
    // its permit until its write. The published bytes of the relays add up to the total, the kept permits and the
    // `neg` sighting; `bb_store_cold_bytes` shows the total. Source of truth: the quota, `Pool::in_use` of the pool of
    // the permits, the parts read after each step, and docs/spec/flow.md#cold-quota (items 2 and 3, the end at 3/4).
    // Race: rows that come while the total holds, into buffers that the next epoch writes and that wait.
    #[tokio::test]
    async fn cold_total_quota_flushes_at_once() {
        const QUOTA: u64 = 2_000_000;
        let db = TempDb::new().await;
        let relays = relays(&db, 3).await;
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months: Vec<u32> = (2021..2024)
            .flat_map(|y| (1..=12).map(move |m| y * 100 + m))
            .collect();
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let pool = Pool::new(1 << 30, 0, 0);
        let in_use = || pool.in_use(PoolKind::Live);
        let relay_bytes = |c: &ColdBytes| c.relays.values().sum::<u64>();
        let mut run = Run::start(&db, CLOCK0, QUOTA).await;
        // The number of the next row.
        let n = std::cell::Cell::new(0);
        // The rows that keep their permits: the index of their month and their bytes.
        let mut kept: Vec<(usize, u64)> = Vec::new();
        // Sends row `n` of the month of index `i`, and returns the cold bytes before and after it.
        let send = async |run: &mut Run, i: usize| {
            let before = run.cold.borrow().clone();
            let e = month_event(&base, starts[i], n.get(), 20_000);
            let (p, _) = received(&pool, &e);
            let r = relays[n.get() % 3];
            run.send(Item::Copy(
                known_copy(&e, r, RECV0 + i64::try_from(n.get()).unwrap()),
                Seen::New,
                p,
            ))
            .await;
            run.settle().await;
            n.set(n.get() + 1);
            (before, run.cold.borrow().clone(), e)
        };
        let mut first = None;
        loop {
            let i = n.get() % months.len();
            let (before, c, e) = send(&mut run, i).await;
            first.get_or_insert(e);
            assert!(!before.hold && c.total <= QUOTA, "{c:?}");
            assert_eq!(run.gauge("bb_store_cold_bytes"), c.total);
            let bytes = relay_bytes(&c) - relay_bytes(&before);
            if before.total + bytes <= QUOTA {
                assert_eq!((c.total, in_use()), (before.total + bytes, 0), "{c:?}");
                assert_eq!(c.hold, c.total == QUOTA, "{c:?}");
            } else {
                assert!(c.hold, "{c:?}");
                assert_eq!((c.total, in_use()), (before.total, bytes), "{c:?}");
                kept.push((i, bytes));
            }
            if c.hold {
                break;
            }
        }
        // Rows that come while it holds: of the 3 months that the first epoch writes and of the last month.
        let at_hold = run.cold.borrow().total;
        for i in [0, 1, 2, months.len() - 1] {
            let held = in_use();
            let (before, c, _) = send(&mut run, i).await;
            let bytes = relay_bytes(&c) - relay_bytes(&before);
            assert!(c.hold && bytes > 20_000, "{c:?}");
            assert_eq!((c.total, in_use()), (at_hold, held + bytes), "{c:?}");
            kept.push((i, bytes));
        }
        // A `neg` sighting of the first body, which waits in the buffer of the first month.
        let first = first.unwrap();
        let mut map = Map::new();
        map.enter(&known_copy(&first, relays[0], RECV0), 1);
        let before = run.cold.borrow().clone();
        run.send(Item::Announced {
            id: map.known_id(&first.id).unwrap(),
            relay: relays[2],
            access: Access::Anon,
            recv_ms: RECV0 + i64::try_from(n.get()).unwrap(),
        })
        .await;
        run.settle().await;
        let c = run.cold.borrow().clone();
        assert_eq!(relay_bytes(&c) - relay_bytes(&before), 48);
        assert_eq!(c.total, at_hold, "{c:?}");
        // The bytes of the kept permits of the rows of the months not yet written.
        let kept_bytes = |kept: &[(usize, u64)], written: usize| -> u64 {
            kept.iter()
                .filter(|(i, _)| *i >= written)
                .map(|(_, b)| b)
                .sum()
        };
        assert_eq!(in_use(), kept_bytes(&kept, 0));
        assert_eq!(relay_bytes(&c), c.total + in_use() + 48);

        let mut seen = HashSet::new();
        let mut written = 0;
        while run.cold.borrow().hold {
            if written == 0 {
                // The first epoch waits at its `batch` row: the permits of its rows stay taken until its ack.
                hold_batch(&db).await;
                let due = run.deadline().await;
                run.clock.set(due);
                batch_waiter(&db, None).await;
                assert_eq!(in_use(), kept_bytes(&kept, 0));
                db.postgres().batch_execute("COMMIT").await.unwrap();
                let want = run.last + 1;
                ack_of(&mut run, want).await;
            } else {
                run.epoch().await;
            }
            let parts: Vec<String> = new_parts(&db, &mut seen).await.into_iter().collect();
            let want: Vec<String> = months[written..(written + 4).min(months.len())]
                .iter()
                .map(u32::to_string)
                .collect();
            assert_eq!(parts, want);
            written += want.len();
            // The permits of the rows of the written months returned with the acknowledgement.
            assert_eq!(in_use(), kept_bytes(&kept, written));
            let c = run.cold.borrow().clone();
            assert_eq!(c.hold, c.total >= QUOTA / 4 * 3, "{c:?}");
            assert!(c.total <= at_hold, "{c:?}");
            assert_eq!(run.gauge("bb_store_cold_bytes"), c.total);
            assert_eq!(relay_bytes(&c), c.total + in_use());
            if written == 4 {
                assert!(c.hold, "{c:?}");
                // A row that would fit now, as 4 parts went out, keeps its permit while the total holds.
                let held = in_use();
                let (before, c, _) = send(&mut run, months.len() - 2).await;
                let bytes = relay_bytes(&c) - relay_bytes(&before);
                assert!(c.total + bytes <= QUOTA, "{c:?}");
                assert_eq!((c.total, in_use()), (before.total, held + bytes), "{c:?}");
                kept.push((months.len() - 2, bytes));
            }
        }
        let c = run.cold.borrow().clone();
        assert!(c.total < QUOTA / 4 * 3 && c.total > 0, "{c:?}");
        // The rows of the last two months keep their permits after the hold, until their write.
        assert!(written < months.len() - 2, "{written}");
        let left = in_use();
        assert!(left >= kept_bytes(&kept, months.len() - 2) && left > 0);
        run.epoch().await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        assert_eq!(in_use(), left);
        run.stop().await;
        assert_eq!(in_use(), 0);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM events FINAL").await,
            u64::try_from(n.get()).unwrap()
        );
        assert_eq!(broken(&db).await, []);
    }

    // Property: a cold month goes out at 8,192 rows or 300 s after its first row, and not 1 ms before; at most 4 a
    // epoch, the one that waited longest first. A final session row, the change of the live `pos` that rides with it
    // and its cursor move wait while the relay has a cold row received before the end of the session, and land in the
    // epoch that writes those rows; a final row of
    // a relay without such rows goes at once. A crash before that leaves the open row, which the restart closes at
    // the relay's `pinned`. The same over random epochs: `random_epochs`, a test of its own so the two run side by
    // side. Source of truth: the rows the test sent, the rows read by SQL, and the invariants of `bigbrotr doctor`
    // (lane store-ops).
    #[tokio::test]
    async fn cold_flush_and_session_order() {
        let db = TempDb::new().await;
        let r = relays(&db, 5).await;
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months = vec![
            202_212, 202_304, 202_305, 202_306, 202_307, 202_308, 202_309, 202_310,
        ];
        let mut f = Feed {
            starts: month_starts(&db, &months).await,
            months,
            base: synthetic(1).remove(0),
            n: 0,
            recv: RECV0,
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut seen = HashSet::new();

        // 8,192 rows: 8,191 wait, the next one sends the month.
        for _ in 0..8_191 {
            run.send(f.copy(r[0], 202_305, 10).0).await;
        }
        run.epoch().await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        run.send(f.copy(r[0], 202_305, 10).0).await;
        run.epoch().await;
        assert_eq!(
            new_parts(&db, &mut seen).await,
            BTreeSet::from(["202305".to_owned()])
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM sightings WHERE created_at < 1700000000"
            )
            .await,
            8_192
        );

        // 300 s: six months whose first rows come 1 ms apart, newest month first.
        let t = run.clock.now();
        for (i, m) in [202_310, 202_309, 202_308, 202_307, 202_306, 202_304]
            .into_iter()
            .enumerate()
        {
            run.settle().await;
            run.clock.set(t + i64::try_from(i).unwrap());
            run.send(f.copy(r[1], m, 10).0).await;
        }
        run.epoch().await;
        run.epoch_at(t + 299_999).await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        let at = run.deadline().await;
        run.epoch_at(at).await;
        let first: BTreeSet<String> = ["202310", "202309", "202308", "202307"]
            .map(str::to_owned)
            .into();
        assert_eq!(new_parts(&db, &mut seen).await, first);
        run.epoch().await;
        let second: BTreeSet<String> = ["202306", "202304"].map(str::to_owned).into();
        assert_eq!(new_parts(&db, &mut seen).await, second);

        // r[2]: three cold rows inside its `req` session, then its final row and history move. r[3]: a final row with
        // no cold row. r[4]: cold rows received after its session ended come before its final row. Each final row
        // carries a change of its relay's live `pos`, which goes into the epoch of the row: with the row of r[2] it
        // waits.
        let t_from = 1_700_000_000;
        let open = |id, relay, started_ms| SessionRow {
            started_ms,
            ..session(id, relay, t_from, t_from + 10, Status::Open)
        };
        for (id, relay) in [(201, r[2]), (203, r[3]), (204, r[4])] {
            run.send(Item::Session(open(id, relay, f.recv), Change::Keep))
                .await;
        }
        let mut held = Vec::new();
        for _ in 0..3 {
            let (item, at) = f.copy(r[2], 202_212, 10);
            held.push(at);
            run.send(item).await;
        }
        let ended = f.recv + 1;
        f.recv = ended + 1;
        let (late, late_at) = f.copy(r[4], 202_212, 10);
        run.send(late).await;
        for (id, relay) in [(201, r[2]), (203, r[3]), (204, r[4])] {
            run.send(Item::Session(
                SessionRow {
                    started_ms: RECV0,
                    ended_ms: ended,
                    ..session(id, relay, t_from, t_from + 10, Status::Ok)
                },
                Change::Set(ended),
            ))
            .await;
            run.send(Item::Cursor(history(relay, t_from))).await;
        }
        run.send(Item::Watermark(f.recv + 1)).await;
        run.epoch().await;
        assert_eq!(status_of(&db, 201).await.0, "open");
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            None
        );
        assert_eq!(db.store().cursor(r[2], Stream::Live).await.unwrap(), None);
        assert_eq!(pinned_of(&db, r[2]).await, Some(held[0]));
        for (id, relay) in [(203, r[3]), (204, r[4])] {
            assert_eq!(status_of(&db, id).await, ("ok".to_owned(), ended));
            assert_eq!(
                db.store().cursor(relay, Stream::History).await.unwrap(),
                Some(i64::try_from(t_from).unwrap())
            );
            assert_eq!(
                db.store().cursor(relay, Stream::Live).await.unwrap(),
                Some(ended)
            );
        }
        assert_eq!(pinned_of(&db, r[4]).await, Some(late_at));
        let at = run.clock.now() + 300_000;
        run.epoch_at(at).await;
        assert_eq!(status_of(&db, 201).await, ("ok".to_owned(), ended));
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        assert_eq!(
            db.store().cursor(r[2], Stream::Live).await.unwrap(),
            Some(ended)
        );
        assert_eq!(present(&db, r[2]).await.len(), 3);
        assert_eq!(
            (pinned_of(&db, r[2]).await, pinned_of(&db, r[4]).await),
            (None, None)
        );

        // The crash while a final row waits: the restart closes the open row at `pinned`, before W.
        run.send(Item::Session(open(205, r[2], f.recv), Change::Keep))
            .await;
        let (item, pinned) = f.copy(r[2], 202_212, 10);
        run.send(item).await;
        run.send(Item::Session(
            SessionRow {
                started_ms: pinned - 1,
                ended_ms: pinned + 5,
                ..session(205, r[2], t_from, t_from + 10, Status::Ok)
            },
            Change::Keep,
        ))
        .await;
        run.send(Item::Watermark(pinned + 10)).await;
        run.epoch().await;
        assert_eq!(pinned_of(&db, r[2]).await, Some(pinned));
        run.crash().await;
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        assert_eq!(
            status_of(&db, 205).await,
            ("interrupted".to_owned(), pinned)
        );
        let invariants = invariants(&db).await;
        for name in ["sessions_beyond_data", "cursors_beyond_acknowledged"] {
            assert!(invariants.contains(&(name, 0)), "{name}: {invariants:?}");
        }
    }

    // Property: a month that is hot for only part of an epoch leaves no sighting in the record without its body. The
    // body of an event waits in the buffer of its cold month; the month turns hot, a known copy and a `neg`
    // announcement of the event go into the open epoch, and the month turns cold before the seal: the epoch that holds
    // the two sightings holds the body. The same holds when the month turns hot while the epoch before is sealed and
    // its transaction is refused; and a kill right after the month turned hot loses no row below `pinned`, so a
    // restart from `pinned` writes the event once. The writer runs as the user `collect`, with its grants. Source of
    // truth: the invariants of `bigbrotr doctor` (lane store-ops), the rows read by SQL, and docs/spec/flow.md#epoch
    // ("Hot and cold months").
    #[tokio::test]
    async fn hot_for_part_of_an_epoch() {
        let db = TempDb::new().await;
        let r = relays(&db, 3).await;
        let months = [202_305, 202_304, 202_303];
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let bytes = w.cold();
        let mut map = Map::new();
        let hot = |m: Option<u32>| Hot::History(m.into_iter().collect());
        let of = async |db: &TempDb, e: &Event, table: &str| {
            ch_count(
                db,
                &format!(
                    "SELECT count() FROM {table} FINAL WHERE hex(id) = '{}'",
                    id_hex(e)
                ),
            )
            .await
        };

        // The probe of the review: body, hot, known copy and `neg`, cold, seal.
        let x = month_event(&base, starts[0], 0, 40);
        let mut epoch = testkit::epoch(1);
        let a = known_copy(&x, r[0], RECV0);
        let seen = map.enter(&a, 1);
        assert!(matches!(seen, Seen::New), "{seen:?}");
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        assert!(bytes.borrow().relays.contains_key(&r[0]));
        cold.set_hot(hot(Some(months[0])));
        let b = known_copy(&x, r[1], RECV0 + 1);
        let seen = map.enter(&b, 1);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0);
        // The buffer left with the copy, and its bytes with it.
        assert_eq!(*bytes.borrow(), ColdBytes::default());
        let known = map.known_id(&x.id).unwrap();
        cold.announced(&mut epoch, known, r[2], Access::Anon, RECV0 + 2, CLOCK0);
        cold.set_hot(hot(None));
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 2);
        w.commit(&epoch).await.unwrap();
        map.confirm(1);
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &x, "events").await, of(&db, &x, "sightings").await),
            (1, 3)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);

        // The month turns hot and cold again while the epoch before is sealed and its transaction refused.
        let y = month_event(&base, starts[1], 1, 40);
        let mut epoch = testkit::epoch(2);
        let a = known_copy(&y, r[0], RECV0 + 3);
        let seen = map.enter(&a, 2);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 3);
        w.commit(&epoch).await.unwrap();
        map.confirm(2);
        assert_eq!(pinned_of(&db, r[0]).await, Some(RECV0 + 3));
        let mut sealed = testkit::epoch(3);
        cold.fill(&mut sealed, CLOCK0 + 2_000, false);
        testkit::seal(&mut sealed, CLOCK0 + 2_000, RECV0 + 3);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&sealed).await.is_err());
        let mut epoch = testkit::epoch(4);
        cold.set_hot(hot(Some(months[1])));
        let b = known_copy(&y, r[1], RECV0 + 4);
        let seen = map.enter(&b, 4);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0 + 2_000);
        cold.set_hot(hot(None));
        db.allow_insert_postgres("batch").await;
        w.commit(&sealed).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &y, "sightings").await, 0);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 4);
        w.commit(&epoch).await.unwrap();
        map.confirm(4);
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &y, "events").await, of(&db, &y, "sightings").await),
            (1, 2)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);

        // The kill right after the month turned hot: the open epoch is lost, `pinned` still covers the body.
        let z = month_event(&base, starts[2], 2, 40);
        let mut epoch = testkit::epoch(5);
        let a = known_copy(&z, r[0], RECV0 + 5);
        let seen = map.enter(&a, 5);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0 + 4_000);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 5);
        w.commit(&epoch).await.unwrap();
        let mut epoch = testkit::epoch(6);
        cold.set_hot(hot(Some(months[2])));
        let b = known_copy(&z, r[1], RECV0 + 6);
        let seen = map.enter(&b, 6);
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0 + 4_000);
        drop((w, cold, epoch, map));
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &z, "sightings").await, 0);
        assert_eq!(pinned_of(&db, r[0]).await, Some(RECV0 + 5));
        let (mut w, mut cold) = random_writer(&db).await;
        let mut epoch = testkit::epoch(6);
        cold.copy(
            &mut epoch,
            known_copy(&z, r[0], RECV0 + 5),
            Seen::New,
            permit(),
            CLOCK0 + 6_000,
        );
        cold.fill(&mut epoch, CLOCK0 + 6_000, true);
        testkit::seal(&mut epoch, CLOCK0 + 6_000, RECV0 + 6);
        w.commit(&epoch).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &z, "events").await, of(&db, &z, "sightings").await),
            (1, 1)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);
    }

    /// The `wanted` keys `(id, relay)` of `db`, the id as upper hex.
    async fn wanted_keys(db: &TempDb) -> BTreeSet<(String, u32)> {
        db.postgres()
            .query("SELECT id, relay FROM wanted", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|r| {
                let id: Vec<u8> = r.get(0);
                let relay: i32 = r.get(1);
                (hex::encode_upper(id), u32::try_from(relay).unwrap())
            })
            .collect()
    }

    /// The pairs `(id, relay)` of the sightings of `db`.
    async fn sighting_keys(db: &TempDb) -> HashSet<(String, u32)> {
        db.clickhouse()
            .query("SELECT DISTINCT hex(id), relay FROM sightings")
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    // Property: a cursor move that deletes `wanted` rows commits only after every cold row of its relay sent before
    // it, so each announcer of a body keeps its `wanted` row or has its sighting, at every acknowledgement and after a
    // crash. The body of a cold month comes from S, A and B announced it: S's copy, the `neg` sightings of A and B,
    // then the moves that delete the three `wanted` rows, as collect sends them at the final row (docs/spec/
    // collect.md#nip77). The epoch acknowledged before the month goes out keeps all three rows; the epoch that writes
    // the month deletes them. A cold row of A sent after its move does not hold the move (else a relay that keeps
    // sending cold rows would hold its deletes for ever), and a move without `wanted` ids does not wait for cold rows.
    // A kill while the sightings wait in the cold buffer leaves all three rows. Source of truth: the `wanted` and
    // `sightings` rows read by SQL against the ids the test announced; the invariants of `bigbrotr doctor`.
    #[tokio::test]
    async fn wanted_delete_waits_for_cold_sightings() {
        let db = TempDb::new().await;
        let r = relays(&db, 3).await;
        let (s, a, b) = (r[0], r[1], r[2]);
        let months = [202_305, 202_304, 202_303];
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut map = Map::new();
        let at = std::time::SystemTime::UNIX_EPOCH;
        let delete = |relay: RelayId, e: &Event| CursorMove {
            relay,
            stream: Stream::History,
            pos: Change::Keep,
            pinned: Change::Keep,
            wanted: vec![e.id],
        };
        // S serves `e` (then `plain` goes), A and B announced it: their rows, then what collect sends at the final row
        // of S's session.
        let announce = |cold: &mut Cold,
                        epoch: &mut Epoch,
                        map: &mut Map,
                        e: &Event,
                        n: u64,
                        recv,
                        now,
                        plain: Option<CursorMove>| {
            let copy = known_copy(e, s, recv);
            let seen = map.enter(&copy, n);
            cold.copy(epoch, copy, seen, permit(), now);
            if let Some(c) = plain {
                cold.cursor(epoch, c);
            }
            let known = map.known_id(&e.id).unwrap();
            for relay in [a, b] {
                cold.announced(epoch, known, relay, Access::Anon, recv, now);
            }
            for relay in [s, a, b] {
                cold.cursor(epoch, delete(relay, e));
            }
        };
        let all = |e: &Event| -> BTreeSet<(String, u32)> {
            [s, a, b].iter().map(|r| (id_hex(e), r.0)).collect()
        };
        let mut number = 0;
        let commit = async |w: &mut Writer, mut epoch: Epoch, at: i64| {
            testkit::seal(&mut epoch, at, RECV0 + 100);
            w.commit(&epoch).await.unwrap();
        };

        let x = month_event(&base, starts[0], 0, 40);
        for relay in [s, a, b] {
            wanted::insert(
                db.postgres(),
                i32::try_from(relay.0).unwrap(),
                at,
                &[x.id.0],
            )
            .await
            .unwrap();
        }
        number += 1;
        let mut epoch = testkit::epoch(number);
        // A closed session of S, so its history cursor may move; then that move, without `wanted` ids, sent after S's
        // cold copy: it goes at once.
        let t_from = 1_700_000_000;
        cold.session(
            &mut epoch,
            SessionRow {
                started_ms: RECV0 - 10,
                ended_ms: RECV0 - 1,
                ..session(900, s, t_from, t_from + 1, Status::Ok)
            },
            Change::Keep,
        );
        let plain = Some(history(s, t_from));
        announce(
            &mut cold, &mut epoch, &mut map, &x, number, RECV0, CLOCK0, plain,
        );
        // A's cold row of another month, sent after its move, 1 ms later: its buffer is due 1 ms after `x`'s.
        let late = month_event(&base, starts[1], 1, 40);
        let copy = known_copy(&late, a, RECV0 + 1);
        let seen = map.enter(&copy, number);
        cold.copy(&mut epoch, copy, seen, permit(), CLOCK0 + 1);
        cold.fill(&mut epoch, CLOCK0 + 1, false);
        commit(&mut w, epoch, CLOCK0 + 1).await;
        map.confirm(number);
        assert_eq!(wanted_keys(&db).await, all(&x));
        assert!(sighting_keys(&db).await.is_empty());
        assert_eq!(
            db.store().cursor(s, Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        number += 1;
        let mut epoch = testkit::epoch(number);
        cold.fill(&mut epoch, CLOCK0 + 299_999, false);
        commit(&mut w, epoch, CLOCK0 + 299_999).await;
        assert_eq!(wanted_keys(&db).await, all(&x));
        // `x`'s month goes out; A's later row stays and does not hold A's delete.
        number += 1;
        let mut epoch = testkit::epoch(number);
        cold.fill(&mut epoch, CLOCK0 + 300_000, false);
        commit(&mut w, epoch, CLOCK0 + 300_000).await;
        assert_eq!(wanted_keys(&db).await, BTreeSet::new());
        let seen = sighting_keys(&db).await;
        for (id, relay) in all(&x) {
            assert!(seen.contains(&(id, relay)), "{relay}: {seen:?}");
        }
        assert_eq!(pinned_of(&db, a).await, Some(RECV0 + 1));
        assert_eq!(broken(&db).await, []);

        // The kill while the sightings of `y` wait: every announcer keeps its `wanted` row.
        let y = month_event(&base, starts[2], 2, 40);
        for relay in [s, a, b] {
            wanted::insert(
                db.postgres(),
                i32::try_from(relay.0).unwrap(),
                at,
                &[y.id.0],
            )
            .await
            .unwrap();
        }
        number += 1;
        let mut epoch = testkit::epoch(number);
        announce(
            &mut cold,
            &mut epoch,
            &mut map,
            &y,
            number,
            RECV0 + 2,
            CLOCK0 + 300_000,
            None,
        );
        cold.fill(&mut epoch, CLOCK0 + 302_000, false);
        commit(&mut w, epoch, CLOCK0 + 302_000).await;
        assert_eq!(wanted_keys(&db).await, all(&y));
        drop((w, cold, map));
        let seen = sighting_keys(&db).await;
        let wanted = wanted_keys(&db).await;
        for key in all(&y) {
            assert!(
                wanted.contains(&key) || seen.contains(&key),
                "{key:?}: neither its wanted row nor its sighting"
            );
        }
        assert_eq!(broken(&db).await, []);
    }

    /// The copies of `cold_flush_and_session_order`: each of a new event of its month, received 1 ms after the one
    /// before.
    struct Feed {
        months: Vec<u32>,
        starts: Vec<u64>,
        base: Event,
        n: usize,
        recv: i64,
    }

    impl Feed {
        fn copy(&mut self, relay: RelayId, month: u32, size: usize) -> (Item, i64) {
            self.n += 1;
            self.recv += 1;
            let at = self.months.iter().position(|&m| m == month).unwrap();
            let e = month_event(&self.base, self.starts[at], self.n, size);
            (
                Item::Copy(known_copy(&e, relay, self.recv), Seen::New, permit()),
                self.recv,
            )
        }
    }

    /// The months of the random epochs: two hot, five cold.
    const RANDOM_MONTHS: [u32; 7] = [
        202_612, 202_611, 202_301, 202_302, 202_303, 202_304, 202_305,
    ];
    /// The steps that a random epoch can refuse.
    const FAULTS: [&str; 6] = [
        "events",
        "sightings",
        "id_index",
        "tags",
        "sessions",
        "batch",
    ];

    /// A step of a random epoch, in the order the chain receives it.
    #[derive(Clone, Debug)]
    enum Op {
        /// A new event of a month, from a relay.
        Copy(usize, usize),
        /// One of the 4 newest events again, often still in a cold buffer, from the relay this many places after the
        /// one that brought it: a copy, or a `neg` announcement when true.
        Again(prop::sample::Index, usize, bool),
        /// The hot history month becomes this cold month, or none.
        Hot(Option<usize>),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => (0..3usize, 0..RANDOM_MONTHS.len()).prop_map(|(k, m)| Op::Copy(k, m)),
            3 => (any::<prop::sample::Index>(), 1..3usize, any::<bool>())
                .prop_map(|(i, off, neg)| Op::Again(i, off, neg)),
            2 => prop::option::of(2..RANDOM_MONTHS.len()).prop_map(Op::Hot),
        ]
    }

    #[derive(Clone, Debug)]
    struct Random {
        ops: Vec<Op>,
        /// Per relay: 1 opens a session, 2 ends the open one, 0 neither.
        sessions: Vec<u8>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn random() -> impl Strategy<Value = Random> {
        (
            prop::collection::vec(op(), 0..20),
            prop::collection::vec(0..3u8, 3),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, sessions, advance_ms, fault, crash)| Random {
                ops,
                sessions,
                advance_ms,
                fault,
                crash,
            })
    }

    /// A row that the random epochs sent: its id, relay, receive time, and whether a crash lost it.
    struct Sent {
        id: String,
        relay: usize,
        recv: i64,
        lost: bool,
    }

    async fn refuse_step(db: &TempDb, step: &str, on: bool) {
        match (step, on) {
            ("batch", true) => db.refuse_insert_postgres("batch").await,
            ("batch", false) => db.allow_insert_postgres("batch").await,
            (table, true) => db
                .clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} ADD CONSTRAINT refuse CHECK 0"
                ))
                .execute()
                .await
                .unwrap(),
            (table, false) => db
                .clickhouse()
                .query(&format!("ALTER TABLE {table} DROP CONSTRAINT refuse"))
                .execute()
                .await
                .unwrap(),
        }
    }

    /// The writer of the random epochs: the hot months of `CLOCK0`, its own `Cold`.
    async fn random_writer(db: &TempDb) -> (Writer, Cold) {
        let w = db.writer().await.with_inputs(Inputs {
            hot: tokio::sync::watch::channel(Hot::History(BTreeSet::new())).1,
            ..Inputs::default()
        });
        let cold = Cold::of(&w);
        (w, cold)
    }

    /// The checks of a random epoch, after a refused commit and after an acknowledged one: no final row before a row
    /// of its relay received in its window; each `neg` announcement `(id, relay)` keeps its `wanted` row or has its
    /// sighting; after an acknowledgement, each `pinned` is the oldest row of its relay that is neither in the record
    /// nor lost; `doctor` finds no session beyond data, no cursor beyond acknowledged data, no sighting without its
    /// body.
    async fn random_checks(
        db: &TempDb,
        relays: &[RelayId],
        sent: &[Sent],
        announced: &[(String, usize)],
        acked: bool,
        at: &str,
    ) {
        let present: HashSet<(String, u32)> = db
            .clickhouse()
            .query("SELECT DISTINCT hex(id), relay FROM sightings")
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect();
        let finals: Vec<(u32, i64, i64)> = db
            .clickhouse()
            .query(
                "SELECT relay, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
                 WHERE status != 'open'",
            )
            .fetch_all()
            .await
            .unwrap();
        let wanted = wanted_keys(db).await;
        for (id, k) in announced {
            let key = (id.clone(), relays[*k].0);
            assert!(
                wanted.contains(&key) || present.contains(&key),
                "{at}: the announcement {key:?} has neither its wanted row nor its sighting"
            );
        }
        for (relay, started, ended) in finals {
            for s in sent.iter().filter(|s| relays[s.relay].0 == relay) {
                if (started..ended).contains(&s.recv) {
                    assert!(
                        present.contains(&(s.id.clone(), relay)),
                        "{at}: a final row of relay {relay} ending at {ended} before its row at {}",
                        s.recv
                    );
                }
            }
        }
        if acked {
            for (k, &relay) in relays.iter().enumerate() {
                let oldest = sent
                    .iter()
                    .filter(|s| {
                        s.relay == k && !s.lost && !present.contains(&(s.id.clone(), relay.0))
                    })
                    .map(|s| s.recv)
                    .min();
                assert_eq!(pinned_of(db, relay).await, oldest, "{at}: relay {k}");
            }
        }
        // A final row of an epoch whose transaction failed ends after the W committed: doctor counts it until the
        // retry commits, as it counts any session of an open epoch transaction.
        let invariants = invariants(db).await;
        let names: &[&str] = if acked {
            &[
                "sessions_beyond_data",
                "cursors_beyond_acknowledged",
                "sightings_without_event",
            ]
        } else {
            &["cursors_beyond_acknowledged", "sightings_without_event"]
        };
        for &name in names {
            assert!(
                invariants.contains(&(name, 0)),
                "{at}: {name}: {invariants:?}"
            );
        }
    }

    // Property: the order of `cold_flush_and_session_order` over 200 random epochs of hot and cold rows, known copies
    // and `neg` announcements of earlier events, sessions and moves, with a hot month that turns on and off inside an
    // epoch, a refused step or none and some crashes: a final row is never in the record before a row of its relay
    // received in its window, `pinned` is the receive time of the oldest row of its relay not in the record, and
    // `doctor` finds no session beyond data, no cursor beyond acknowledged data and no sighting without its body.
    // Source of truth: the rows the test sent, the rows read by SQL, and the invariants of `bigbrotr doctor` (lane
    // store-ops).
    #[tokio::test]
    async fn random_epochs() {
        let db = TempDb::new().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = TestRunner::deterministic();
        let strategy = random();
        let mut sent: Vec<Sent> = Vec::new();
        // Each `neg` announcement `(id, relay)`: its `wanted` row, written first, is deleted by a move after it.
        let mut announced: Vec<(String, usize)> = Vec::new();
        // Each event sent new, and the relay that brought it.
        let mut bodies: Vec<(Event, usize)> = Vec::new();
        let mut map = Map::new();
        let mut open: [Option<(u64, i64)>; 3] = [None; 3];
        let (mut now, mut recv, mut number, mut next_session) = (CLOCK0, RECV0, 0, 300);
        for step in 0..200 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k, neg) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k, false)
                    }
                    Op::Again(i, off, neg) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3, *neg)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                // A relay that already has a sighting of the id, not lost, adds no row.
                let id = id_hex(&e);
                if sent.iter().any(|s| s.id == id && s.relay == k && !s.lost) {
                    continue;
                }
                recv += 1;
                if neg {
                    let Some(known) = map.known_id(&e.id) else {
                        continue;
                    };
                    let relay = relays[k];
                    wanted::insert(
                        db.postgres(),
                        i32::try_from(relay.0).unwrap(),
                        std::time::SystemTime::UNIX_EPOCH,
                        &[e.id.0],
                    )
                    .await
                    .unwrap();
                    cold.announced(&mut epoch, known, relay, Access::Anon, recv, now);
                    cold.cursor(
                        &mut epoch,
                        CursorMove {
                            relay,
                            stream: Stream::History,
                            pos: Change::Keep,
                            pinned: Change::Keep,
                            wanted: vec![e.id],
                        },
                    );
                    announced.push((id.clone(), k));
                } else {
                    let a = known_copy(&e, relays[k], recv);
                    let seen = map.enter(&a, number);
                    cold.copy(&mut epoch, a, seen, permit(), now);
                }
                sent.push(Sent {
                    id,
                    relay: k,
                    recv,
                    lost: false,
                });
            }
            for (k, &what) in c.sessions.iter().enumerate() {
                match (what, open[k]) {
                    (1, None) => {
                        recv += 1;
                        next_session += 1;
                        open[k] = Some((next_session, recv));
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: recv,
                                ..session(next_session, relays[k], 0, 1, Status::Open)
                            },
                            Change::Keep,
                        );
                    }
                    (2, Some((id, started))) => {
                        recv += 1;
                        let t_from = 1_700_000_000 + id;
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: started,
                                ended_ms: recv,
                                ..session(id, relays[k], t_from, t_from + 1, Status::Ok)
                            },
                            Change::Keep,
                        );
                        cold.cursor(&mut epoch, history(relays[k], t_from));
                        open[k] = None;
                    }
                    _ => {}
                }
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            if c.crash {
                // The writer dies with the sealed epoch and the cold rows: what the record lacks now is lost.
                let present: HashSet<(String, u32)> = db
                    .clickhouse()
                    .query("SELECT DISTINCT hex(id), relay FROM sightings")
                    .fetch_all()
                    .await
                    .unwrap()
                    .into_iter()
                    .collect();
                for s in &mut sent {
                    s.lost = !present.contains(&(s.id.clone(), relays[s.relay].0));
                }
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                map = Map::new();
                w.close_open_sessions().await.unwrap();
                open = [None; 3];
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                // As the new writer numbers: after the last `batch` and `epoch_journal` row.
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            map.confirm(number);
            random_checks(&db, &relays, &sent, &announced, true, &at).await;
        }
        while !cold.is_empty() {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
        }
        random_checks(&db, &relays, &sent, &announced, true, "drained").await;
        assert!(sent.iter().any(|s| s.lost), "no crash lost a row");
        assert!(sent.len() > bodies.len(), "no event came again");
        assert!(!announced.is_empty(), "no neg announcement");
    }

    /// The live `pos` of `relay` by SQL: `None` with no position or no cursor row.
    async fn live_pos(db: &TempDb, relay: RelayId) -> Option<i64> {
        db.postgres()
            .query_opt(
                "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'live'",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .and_then(|r| r.get(0))
    }

    /// The status of session `id` by SQL as the user `reader`; "none" before its first row.
    async fn status_read(db: &TempDb, id: u64) -> String {
        db.clickhouse_as("reader")
            .query("SELECT toString(status) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_optional::<String>()
            .await
            .unwrap()
            .unwrap_or_else(|| "none".to_owned())
    }

    /// The open row of live session `id` of `relay`.
    fn live_open(id: u64, relay: RelayId) -> SessionRow {
        SessionRow {
            method: SessionMethod::Live,
            started_ms: RECV0 - 10_000,
            ..session(id, relay, 0, 0, Status::Open)
        }
    }

    /// The final row of live session `id` of `relay`, ended at `ended`.
    fn live_final(id: u64, relay: RelayId, ended: i64) -> SessionRow {
        SessionRow {
            ended_ms: ended,
            status: Status::Ok,
            ..live_open(id, relay)
        }
    }

    // Property: the moves of one live `pos` that wait for the cold rows of their relay are written in the order in
    // which collect sent them, not in the order of their `ended`. A gap start t1, its answer (a clear) and a new gap
    // start t2 with the earliest `ended`, held by one cold row and released in one epoch, leave `pos` = t2; t1 and the
    // clear alone leave NULL. When the cold wait of t2 ends first (`pinned` moves past its `ended` and past the one of
    // t1, not past the clear's), t1 is written and t2 is not; the clean stop then writes the clear and t2, and `pos`
    // is t2. A history row of the relay, held by the same cold row, does not hold its live rows, and its own history
    // move waits for it. Race: the cold wait ends in another order than the reports, and the stop comes while two
    // rows are held. Restricted: the writer is the user `collect`; the sessions are read as the user `reader`.
    // Source of truth: the order of the rows that the test sent (docs/spec/flow.md#move-order), the `cursor` rows
    // read by SQL, and the invariants of `bigbrotr doctor` (lane store-ops).
    #[tokio::test]
    async fn held_moves_keep_order() {
        let db = TempDb::new().await;
        let r = relays(&db, 3).await;
        let months = vec![202_305, 202_304];
        let mut f = Feed {
            starts: month_starts(&db, &months).await,
            months,
            base: synthetic(1).remove(0),
            n: 0,
            recv: RECV0,
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let t0 = run.clock.now();
        let (t1, t2) = (RECV0 - 2_000, RECV0 - 1_000);

        // One epoch: r[0] sends t1, a clear and t2, whose end is the earliest; r[1] sends t1 and a clear. A cold row
        // of each relay, received before every end, holds them.
        for &relay in &r[..2] {
            run.send(f.copy(relay, 202_305, 10).0).await;
        }
        let ends = [f.recv + 30, f.recv + 20, f.recv + 10];
        let moves = [Change::Set(t1), Change::Clear, Change::Set(t2)];
        let mut ids = Vec::new();
        for (k, &relay) in r[..2].iter().enumerate() {
            for (i, (&ended, &pos)) in ends.iter().zip(&moves).enumerate().take(3 - k) {
                let id = 10 * (u64::try_from(k).unwrap() + 1) + u64::try_from(i).unwrap();
                run.send(Item::Session(live_open(id, relay), Change::Keep))
                    .await;
                run.send(Item::Session(live_final(id, relay, ended), pos))
                    .await;
                ids.push(id);
            }
        }
        run.send(Item::Watermark(f.recv + 1_000)).await;
        run.epoch().await;
        for &relay in &r[..2] {
            assert_eq!(live_pos(&db, relay).await, None);
        }
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "open");
        }
        run.epoch_at(t0 + 300_000).await;
        assert_eq!(live_pos(&db, r[0]).await, Some(t2));
        assert_eq!(live_pos(&db, r[1]).await, None);
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "ok");
        }

        // r[2]: x1 in a month that goes out first, x2 in one that goes out 100 s later. The history row ends after
        // x2, then t1 ends between x1 and x2, the clear after x2, t2 between x1 and t1.
        let t = run.clock.now();
        let (first, x1) = f.copy(r[2], 202_305, 10);
        run.send(first).await;
        run.epoch_at(t + 100_000).await;
        f.recv += 100;
        let (second, x2) = f.copy(r[2], 202_304, 10);
        run.send(second).await;
        let t_from = 1_700_000_000;
        let history_row = |status| SessionRow {
            started_ms: x1 - 1,
            ended_ms: if status == Status::Open { 0 } else { x2 + 5 },
            ..session(40, r[2], t_from, t_from + 10, status)
        };
        run.send(Item::Session(history_row(Status::Open), Change::Keep))
            .await;
        run.send(Item::Session(history_row(Status::Ok), Change::Keep))
            .await;
        run.send(Item::Cursor(history(r[2], t_from))).await;
        for (id, ended, pos) in [
            (41, x1 + 20, Change::Set(t1)),
            (42, x2 + 10, Change::Clear),
            (43, x1 + 10, Change::Set(t2)),
        ] {
            run.send(Item::Session(live_open(id, r[2]), Change::Keep))
                .await;
            run.send(Item::Session(live_final(id, r[2], ended), pos))
                .await;
        }
        run.send(Item::Watermark(x2 + 1_000)).await;
        run.epoch_at(t + 300_000).await;
        assert_eq!(pinned_of(&db, r[2]).await, Some(x2));
        assert_eq!(live_pos(&db, r[2]).await, Some(t1));
        let statuses = [
            status_read(&db, 40).await,
            status_read(&db, 41).await,
            status_read(&db, 42).await,
            status_read(&db, 43).await,
        ];
        assert_eq!(statuses, ["open", "ok", "open", "open"]);
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            None
        );

        run.stop().await;
        assert_eq!(live_pos(&db, r[2]).await, Some(t2));
        assert_eq!(pinned_of(&db, r[2]).await, None);
        for id in 40..44 {
            assert_eq!(status_read(&db, id).await, "ok", "{id}");
        }
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        assert_eq!(broken(&db).await, []);
    }

    /// The changes that the test sent for one cursor column, in order, after the value before any change (`None`),
    /// and the place of the committed one.
    struct Column {
        sent: Vec<Option<i64>>,
        at: usize,
    }

    impl Column {
        fn new() -> Column {
            Column {
                sent: vec![None],
                at: 0,
            }
        }

        /// The committed value: a change at or after the one committed before, never an earlier one. A NULL takes the
        /// first clear that fits, so a later set that went back would find no place.
        fn committed(&mut self, value: Option<i64>, what: &str) {
            let at = (self.at..self.sent.len())
                .find(|&i| self.sent[i] == value)
                .unwrap_or_else(|| {
                    panic!(
                        "{what}: {value:?} is not a change at or after {} of {:?}",
                        self.at, self.sent
                    )
                });
            self.at = at;
        }

        /// A crash: the changes after the committed one are lost.
        fn crashed(&mut self) {
            self.sent.truncate(self.at + 1);
        }
    }

    /// The final rows of a random epoch: (relay, what, how far its `ended` lies before the newest receive time). What:
    /// 0 a live gap start, 1 a live clear, 2 a history session and its history move.
    #[derive(Clone, Debug)]
    struct Moves {
        ops: Vec<Op>,
        finals: Vec<(usize, u8, i64)>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn moves() -> impl Strategy<Value = Moves> {
        (
            prop::collection::vec(op(), 0..12),
            prop::collection::vec((0..3usize, 0..3u8, 0..40i64), 0..6),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, finals, advance_ms, fault, crash)| Moves {
                ops,
                finals,
                advance_ms,
                fault,
                crash,
            })
    }

    // Property: over 200 random epochs of hot and cold rows, with a refused step or none and some crashes, final rows
    // that move the live `pos` (each set with its own value, or a clear) or a history cursor, whose `ended` lies up to
    // 40 ms before the newest row (so a later row often has the earlier `ended`, and rows wait for cold rows), the
    // committed value of each cursor column never goes back to an earlier change; after the last epoch, with no row
    // held, it is the last change sent. A crash loses only the changes after the committed one. After each
    // acknowledgement `doctor` finds no session beyond data and no cursor beyond acknowledged data. Restricted: the
    // writer is the user `collect`. Source of truth: the list of changes that the test sent, in its order
    // (docs/spec/flow.md#move-order), against the `cursor` rows read by SQL; the invariants of `bigbrotr doctor`.
    #[tokio::test]
    async fn moves_never_go_back() {
        let db = TempDb::new().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = TestRunner::deterministic();
        let strategy = moves();
        let mut live: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut hist: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut last_end = [i64::MIN; 3];
        let (mut bodies, mut crashes, mut passed, mut behind) = (Vec::new(), 0, 0, 0);
        let (mut now, mut recv, mut number, mut next_session, mut t_from) =
            (CLOCK0, RECV0, 0, 300, 1_700_000_000);

        // Reads each column by SQL and checks it against the changes sent.
        async fn check(
            db: &TempDb,
            relays: &[RelayId],
            live: &mut [Column],
            hist: &mut [Column],
            at: &str,
        ) {
            for (k, &relay) in relays.iter().enumerate() {
                live[k].committed(live_pos(db, relay).await, &format!("{at}: live {k}"));
                let h = db.store().cursor(relay, Stream::History).await.unwrap();
                hist[k].committed(h, &format!("{at}: history {k}"));
            }
        }

        for step in 0..200 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k)
                    }
                    Op::Again(i, off, _) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                recv += 1;
                cold.copy(
                    &mut epoch,
                    known_copy(&e, relays[k], recv),
                    Seen::New,
                    permit(),
                    now,
                );
            }
            for &(k, what, back) in &c.finals {
                recv += 1;
                next_session += 1;
                let ended = recv - back;
                if what == 2 {
                    t_from += 1;
                    let row = SessionRow {
                        started_ms: ended - 1,
                        ended_ms: ended,
                        ..session(next_session, relays[k], t_from, t_from + 1, Status::Ok)
                    };
                    cold.session(&mut epoch, row, Change::Keep);
                    cold.cursor(&mut epoch, history(relays[k], t_from));
                    hist[k].sent.push(Some(i64::try_from(t_from).unwrap()));
                    continue;
                }
                if ended < last_end[k] {
                    passed += 1;
                }
                last_end[k] = last_end[k].max(ended);
                let pos = if what == 0 {
                    Change::Set(recv)
                } else {
                    Change::Clear
                };
                cold.session(
                    &mut epoch,
                    SessionRow {
                        started_ms: ended - 1,
                        ..live_final(next_session, relays[k], ended)
                    },
                    pos,
                );
                live[k].sent.push((what == 0).then_some(recv));
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                check(&db, &relays, &mut live, &mut hist, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            if c.crash {
                // The writer dies with the sealed epoch and its held rows: the changes not committed are lost.
                check(&db, &relays, &mut live, &mut hist, &at).await;
                for col in live.iter_mut().chain(hist.iter_mut()) {
                    col.crashed();
                }
                crashes += 1;
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            check(&db, &relays, &mut live, &mut hist, &at).await;
            behind += live
                .iter()
                .chain(&hist)
                .filter(|col| col.at + 1 < col.sent.len())
                .count();
            let invariants = invariants(&db).await;
            for name in ["sessions_beyond_data", "cursors_beyond_acknowledged"] {
                assert!(
                    invariants.contains(&(name, 0)),
                    "{at}: {name}: {invariants:?}"
                );
            }
        }
        while !cold.is_empty() {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
        }
        check(&db, &relays, &mut live, &mut hist, "drained").await;
        for (k, col) in live.iter().chain(&hist).enumerate() {
            assert_eq!(
                col.sent[col.at],
                *col.sent.last().unwrap(),
                "column {k}: {:?}",
                col.sent
            );
        }
        assert_eq!(broken(&db).await, []);
        assert!(crashes > 0, "no crash");
        assert!(
            passed > 0,
            "no live row with an earlier end than a row sent before it"
        );
        assert!(behind > 0, "no acknowledgement with a change still held");
    }

    /// The token of `chain_token`, read here with SQL.
    async fn token(db: &TempDb) -> String {
        db.postgres()
            .query_one("SELECT token::text FROM chain_token", &[])
            .await
            .unwrap()
            .get(0)
    }

    /// The chain id of `table`, in the form of docs/spec/data.md#writer-stopped, built here.
    fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
        format!("chain:{}:{table}:{token}", db.name())
    }

    /// The queries with the id `id` that run, as the admin user reads `system.processes`.
    async fn running(db: &TempDb, id: &str) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM system.processes WHERE query_id = ?")
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    /// The earlier query of a test with the id `id` that runs, by its text (`sleepEachRow`), as the admin user reads
    /// `system.processes`. The `SELECT 1` of a stop carries the same id, and the server lists it until a moment after
    /// its answer (#1518: the entry goes when the server has sent the answer and logged the query), so a count of the
    /// id alone can still find that `SELECT 1`, which writes nothing.
    async fn earlier_running(db: &TempDb, id: &str) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'sleepEachRow') > 0")
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    /// Makes the PostgreSQL table `table` (`n integer`) and holds it locked in a session on a thread of its own, until
    /// the returned sender goes. The thread ends the session then, also when the test panics: the runtime of the test
    /// polls no task while it drops the database, and that drop waits for every insert that waits on the lock.
    async fn hold_locked(db: &TempDb, table: &'static str) -> tokio::sync::oneshot::Sender<()> {
        let url = db.postgres_url();
        let (locked, is_locked) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                let connection = tokio::spawn(connection);
                // Two requests: one with BEGIN would make the CREATE a part of the held transaction.
                pg.batch_execute(&format!("CREATE TABLE {table} (n integer)"))
                    .await
                    .unwrap();
                pg.batch_execute(&format!(
                    "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
                ))
                .await
                .unwrap();
                let _ = locked.send(());
                let _ = released.await;
                drop(pg);
                let _ = connection.await;
            });
        });
        is_locked
            .await
            .unwrap_or_else(|_| panic!("the lock session ended before its lock"));
        release
    }

    /// Waits until `n` `id_index` inserts run (`system.processes`) and `n` sessions of this database wait on a lock
    /// (`pg_stat_activity`): the held inserts of `skipped_locator_runs_beside_next_epoch`. The server lists an insert,
    /// and its view reaches the lock, some time after the client sent it; neither count goes down while the lock is
    /// held, so a count above `n` or a count that never comes fails.
    async fn until_held(db: &TempDb, n: u8) {
        let inserts = "SELECT count() FROM system.processes WHERE current_database = currentDatabase() \
                       AND query_kind = 'Insert' AND startsWith(query, 'INSERT INTO `id_index`')";
        let waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                       AND wait_event_type = 'Lock'";
        let mut held = (0, 0);
        for _ in 0..10_000 {
            held = (ch_count(db, inserts).await, pg_count(db, waiting).await);
            assert!(
                held.0 <= n.into() && held.1 <= n.into(),
                "{held:?} held, not {n}"
            );
            if held == (n.into(), n.into()) {
                return;
            }
        }
        panic!("{held:?} held, not {n}");
    }

    /// Waits until a query with the id `id` runs: the server lists a query some time after its client sent it. `task`
    /// sends it; a task that ends first (the query failed, or was done) is the failure, so the wait is for a fact on
    /// either side and has no wall-clock bound.
    async fn until_running<T>(db: &TempDb, id: &str, task: &tokio::task::JoinHandle<T>) {
        while running(db, id).await != 1 {
            assert!(
                !task.is_finished(),
                "the query {} ended before it ran",
                id.len()
            );
        }
    }

    /// A query of `ch` with the id `id` that runs until it is stopped: 10,000 blocks of 100 rows, each block 0.1 s, so
    /// the engine checks a cancel between blocks. Its client is held by the task.
    fn hold(
        ch: clickhouse::Client,
        id: &str,
    ) -> tokio::task::JoinHandle<Result<(), clickhouse::error::Error>> {
        let id = id.to_owned();
        tokio::spawn(async move {
            ch.query(
                "SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
            )
            .with_setting("query_id", id)
            .execute()
            .await
        })
    }

    /// Stops the query `id` that this test started, as the admin user, and waits for it to end.
    async fn kill(db: &TempDb, id: &str) {
        db.clickhouse()
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(id)
            .execute()
            .await
            .unwrap();
        assert_eq!(running(db, id).await, 0);
    }

    /// The text and the debug form of `e`: neither may hold the token.
    fn has_token(e: &bigbrotr_store::Error, token: &str) -> bool {
        e.to_string().contains(token) || format!("{e:?}").contains(token)
    }

    // Property: an `events` INSERT with the chain id whose client died still runs on the server, and the start of the
    // next process stops it: `chain_inserts_running` is 1 before `stop_earlier_inserts`; when it returns, the admin
    // user finds that insert in `system.processes` no more, and no row of it is in `events`. Not `chain_inserts_running`
    // after the stop: it also counts the stop's own `SELECT 1`, which the server lists until a moment after its answer
    // (`earlier_running`). Source of truth: the id built here from the token read by SQL, `system.processes` as the
    // admin user, and docs/spec/data.md#writer-stopped (the server goes on with an INSERT after its client dies). The
    // insert of 400,000 rows is held by the engine for a known time (one sleep per block of 1,000 rows), never by its
    // size, so its run is no race.
    #[tokio::test]
    async fn earlier_insert_cancelled_at_start() {
        let db = TempDb::new().await;
        let id = chain_id(&db, "events", &token(&db).await);
        let ch = db.clickhouse_as("collect");
        let insert = tokio::spawn({
            let id = id.clone();
            async move {
                ch.query(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                     toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers(400000) \
                     WHERE sleepEachRow(0.0001) = 0 SETTINGS max_block_size = 1000",
                )
                .with_setting("query_id", id)
                .execute()
                .await
            }
        });
        until_running(&db, &id, &insert).await;
        // The client dies: its connection closes, and the server goes on with the insert.
        insert.abort();
        assert!(insert.await.unwrap_err().is_cancelled());
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 1);
        assert_eq!(earlier_running(&db, &id).await, 1);

        db.writer().await.stop_earlier_inserts().await.unwrap();
        assert_eq!(earlier_running(&db, &id).await, 0);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
    }

    // Property: two starts that stop the same earlier insert at once leave it running no more, and an error of either
    // holds no token. Source of truth: `system.processes` as the admin user (`earlier_running`), and the token read by
    // SQL.
    #[tokio::test]
    async fn two_starts_stop_one_earlier_insert() {
        let db = TempDb::new().await;
        let token = token(&db).await;
        let id = chain_id(&db, "events", &token);
        let earlier = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &earlier).await;
        let (a, b) = (db.writer().await, db.writer().await);
        let (ra, rb) = tokio::join!(a.stop_earlier_inserts(), b.stop_earlier_inserts());
        for r in [ra, rb] {
            if let Err(e) = r {
                assert!(!has_token(&e, &token), "an error holds the token");
            }
        }
        assert_eq!(earlier_running(&db, &id).await, 0);
        assert!(earlier.await.unwrap().is_err());
    }

    // Property: a locator insert has no chain id, so the `id_index` insert of epoch n, skipped at its deadline and
    // still running on the server, does not fail epoch n + 1: its first commit returns `Ok` while both `id_index`
    // inserts run, and `marked_day` holds the day of n. The inserts of relays, events, sightings and sessions carry
    // the chain id of their table; the locator inserts carry none. Source of truth: a materialized view of `id_index`
    // into a PostgreSQL table that a second session of this test holds locked, so each `id_index` insert waits on
    // that lock until the test ends the session, never on a clock (an insert delay of the table runs out under load,
    // and KILL does not end it); `system.processes`, `system.query_log` and `pg_stat_activity` as the admin user, the
    // ids built here, and the marks read by SQL. The hang guard of each commit fails a writer that waits for the held
    // insert of the epoch before.
    #[tokio::test]
    async fn skipped_locator_runs_beside_next_epoch() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator};
        let db = TempDb::new().await;
        let token = token(&db).await;
        let release = hold_locked(&db, "id_index_hold").await;
        // The PostgreSQL of the tests as ClickHouse reaches it on the network of compose.yaml, with the user and the
        // password of BB_TEST_POSTGRES.
        let pg: tokio_postgres::Config = db.postgres_url().parse().unwrap();
        let password = String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap();
        let ch = db.clickhouse();
        ch.query(&format!(
            "CREATE TABLE id_index_hold (n Int32) \
             ENGINE = PostgreSQL('postgres:5432', '{}', 'id_index_hold', '{}', '{password}')",
            db.name(),
            pg.get_user().unwrap()
        ))
        .execute()
        .await
        .unwrap();
        ch.query("CREATE MATERIALIZED VIEW id_index_held TO id_index_hold AS SELECT 1 AS n FROM id_index")
            .execute()
            .await
            .unwrap();
        let relays = relays(&db, 2).await;
        let events = synthetic(40);
        let mut w = db.writer().await;
        let guard = Duration::from_secs(120);
        tokio::time::timeout(guard, w.commit(&walk(1, &events[..20], &relays, 1_000)))
            .await
            .expect("epoch 1 waited for its held locator insert")
            .unwrap();
        until_held(&db, 1).await;
        tokio::time::timeout(guard, w.commit(&walk(2, &events[20..], &relays, 2_000)))
            .await
            .expect("epoch 2 waited for the held locator insert of epoch 1")
            .unwrap();
        until_held(&db, 2).await;
        let marks = marked_day::list(db.postgres()).await.unwrap();
        assert_eq!(
            marks.iter().map(|m| (m.tbl, m.ins)).collect::<Vec<_>>(),
            [(Locator::IdIndex, i32::from(SEAL_DAY))]
        );
        drop(release);

        ch.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
        let ids: Vec<(String, String)> = ch
            .query(
                "SELECT DISTINCT splitByChar('.', tables[1])[2], query_id FROM system.query_log \
                 WHERE current_database = currentDatabase() AND user = 'collect' AND query_kind = 'Insert' \
                 AND type = 'QueryStart'",
            )
            .fetch_all()
            .await
            .unwrap();
        for (table, id) in &ids {
            if [
                "hosts",
                "relays",
                "events",
                "sightings",
                "checks",
                "sessions",
                "samples",
            ]
            .contains(&table.as_str())
            {
                assert_eq!(id, &chain_id(&db, table, &token), "{table}");
            } else {
                assert!(!id.starts_with("chain:"), "{table} has a chain id");
            }
        }
        let tables: BTreeSet<&str> = ids.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            tables,
            BTreeSet::from([
                "by_author",
                "by_time",
                "events",
                "hosts",
                "id_index",
                "relays",
                "sessions",
                "sightings",
                "tags"
            ])
        );
    }

    // Property: a query of `reader` that holds the public start of a chain id (`chain:<database>:events`), or the id
    // with a wrong token, holds nothing: `stop_earlier_inserts` and the next `Writer::commit` return `Ok`,
    // `chain_inserts_running` is 0, and neither query of `reader` is stopped. `reader` gets ACCESS_DENIED on
    // `system.processes` and `system.query_log`, so it cannot learn the token. Source of truth:
    // docs/spec/security.md#hostile-reader, `system.processes` as the admin user, and the batch row read by SQL.
    #[tokio::test]
    async fn foreign_query_holds_no_chain_id() {
        let db = TempDb::new().await;
        let public = format!("chain:{}:events", db.name());
        let wrong: String = db
            .postgres()
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        let wrong = chain_id(&db, "events", &wrong);
        let held = [
            hold(db.clickhouse_as("reader"), &public),
            hold(db.clickhouse_as("reader"), &wrong),
        ];
        until_running(&db, &public, &held[0]).await;
        until_running(&db, &wrong, &held[1]).await;

        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        w.stop_earlier_inserts().await.unwrap();
        w.commit(&walk(1, &synthetic(20), &relays, 1_000))
            .await
            .unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 0);
        assert_eq!(running(&db, &public).await, 1);
        assert_eq!(running(&db, &wrong).await, 1);

        let reader = db.clickhouse_as("reader");
        for sql in [
            "SELECT query_id FROM system.processes",
            "SELECT query_id FROM system.query_log",
        ] {
            let e = reader
                .query(sql)
                .fetch_all::<String>()
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains("(ACCESS_DENIED)"), "{sql}: {e}");
        }
        kill(&db, &public).await;
        kill(&db, &wrong).await;
        for h in held {
            assert!(h.await.unwrap().is_err());
        }
    }

    // Property: when a query of another user holds the true chain id of `events` (a test that read the token), the
    // replace of the start fails, and so does an epoch: each error names `events` and holds no token; once that query
    // ended, the same epoch is acknowledged. `collect` counts that query: it reads the id of another user's query.
    // Source of truth: the token read by SQL, and the batch row read by SQL.
    #[tokio::test]
    async fn replace_refused_names_the_table() {
        let db = TempDb::new().await;
        let token = token(&db).await;
        let id = chain_id(&db, "events", &token);
        let held = hold(db.clickhouse_as("reader"), &id);
        until_running(&db, &id, &held).await;
        // `collect` reads the id of a query of another user: the whole id counts, whoever runs it.
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 1);

        let relays = relays(&db, 2).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        let e = w.stop_earlier_inserts().await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "events" }),
            "{e}"
        );
        assert!(e.to_string().contains("events"), "{e}");
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(e.exit_code(), 1);
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "events" }),
            "{e}"
        );
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    // Property: a retry beside the writer's own earlier insert, which the server still runs after a lost connection,
    // fails with the error of the held id and acknowledges nothing; once that insert ended, the epoch sent again is
    // acknowledged (docs/spec/data.md#writer-stopped, "The inserts with a chain id"). Source of truth: the token read
    // by SQL, and the batch row read by SQL.
    #[tokio::test]
    async fn retry_beside_own_insert_fails_the_epoch() {
        let db = TempDb::new().await;
        let token = token(&db).await;
        let id = chain_id(&db, "sightings", &token);
        let held = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &held).await;

        let relays = relays(&db, 2).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "sightings" }),
            "{e}"
        );
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    /// One journal entry as docs/spec/data.md#postgresql lays out `epoch_journal.rows`: kind, pubkey, created_at, id,
    /// relay, method, first_seen (ms).
    type Journaled = (u16, [u8; 32], u64, [u8; 32], u32, i8, i64);

    /// The rows of `epoch_journal`, read with SQL: epoch, ins, n, and the entries cut from the bytes here.
    async fn journal(db: &TempDb) -> Vec<(i64, i32, i32, Vec<Journaled>)> {
        let rows = db
            .postgres()
            .query(
                "SELECT epoch, ins, n, rows FROM epoch_journal ORDER BY epoch",
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                let bytes: Vec<u8> = r.get(3);
                assert_eq!(bytes.len() % 87, 0, "a row of {} bytes", bytes.len());
                let entries = bytes
                    .chunks(87)
                    .map(|b| {
                        (
                            u16::from_le_bytes(b[0..2].try_into().unwrap()),
                            b[2..34].try_into().unwrap(),
                            u64::from_le_bytes(b[34..42].try_into().unwrap()),
                            b[42..74].try_into().unwrap(),
                            u32::from_le_bytes(b[74..78].try_into().unwrap()),
                            i8::from_le_bytes(b[78..79].try_into().unwrap()),
                            i64::from_le_bytes(b[79..87].try_into().unwrap()),
                        )
                    })
                    .collect();
                (r.get(0), r.get(1), r.get(2), entries)
            })
            .collect()
    }

    /// The bytes of `entries` in the layout of docs/spec/data.md#postgresql, written here.
    fn journal_bytes(entries: &[Journaled]) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, pubkey, created_at, id, relay, method, first_seen) in entries {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(pubkey);
            out.extend_from_slice(&created_at.to_le_bytes());
            out.extend_from_slice(id);
            out.extend_from_slice(&relay.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&first_seen.to_le_bytes());
        }
        out
    }

    /// A journal row of `epoch` with `entries`, written with SQL as a crash leaves it.
    async fn put_journal(db: &TempDb, epoch: i64, ins: i32, entries: &[Journaled]) {
        let n = i32::try_from(entries.len()).unwrap();
        db.postgres()
            .execute(
                "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4)",
                &[&epoch, &ins, &n, &journal_bytes(entries)],
            )
            .await
            .unwrap();
    }

    /// The sightings that `walk` gives `events` from `relays`: method `req` (2), received at its receive time.
    fn walked(events: &[Event], relays: &[RelayId]) -> BTreeSet<Journaled> {
        let mut out = BTreeSet::new();
        for (i, e) in events.iter().enumerate() {
            for (k, r) in relays.iter().enumerate() {
                let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
                out.insert((e.kind.0, e.pubkey.0, e.created_at, e.id.0, r.0, 2, recv));
            }
        }
        out
    }

    /// A sighting row: created_at, id in hex, relay, method, src, first_seen (ms), ins, kind.
    type SightingOf = (u64, String, u32, i8, u16, i64, u16, u16);

    /// Every sighting after the merge.
    async fn sightings_final(db: &TempDb) -> Vec<SightingOf> {
        db.clickhouse()
            .query(
                "SELECT created_at, hex(id), relay, toInt8(method), src, toUnixTimestamp64Milli(first_seen), ins, \
                 kind FROM sightings FINAL ORDER BY ALL",
            )
            .fetch_all()
            .await
            .unwrap()
    }

    /// The sighting rows that `entries` give with the insert day `ins`, as docs/spec/collect.md#start-stop-crash
    /// (step 3.0) writes them: the journal's values, `src` 0, one row per key at its earliest `first_seen`.
    fn sighting_rows(entries: &[Journaled], ins: u16) -> Vec<SightingOf> {
        let mut first: BTreeMap<([u8; 32], u32, i8), Journaled> = BTreeMap::new();
        for e in entries {
            let old = first.entry((e.3, e.4, e.5)).or_insert(*e);
            old.6 = old.6.min(e.6);
        }
        let mut out: Vec<_> = first
            .values()
            .map(|(kind, _, created_at, id, relay, method, seen)| {
                (
                    *created_at,
                    hex::encode_upper(id),
                    *relay,
                    *method,
                    0,
                    *seen,
                    ins,
                    *kind,
                )
            })
            .collect();
        out.sort();
        out
    }

    // Property: with the writer held after its `events` step (INSERT on `sightings` refused), `epoch_journal` holds one
    // row of the epoch with one entry per sighting whose id has a body row in the epoch: the `events` key of the body,
    // relay, method, first_seen, and the epoch's `ins`; a sighting of an id stored by an earlier epoch is not in it. A
    // second try of the same epoch leaves the same one row. After the transaction no row is left, and none after the
    // epoch is sent again after its ack. An epoch with no body row, and an epoch with provenance `off` (bodies, no
    // sighting), held after the same step, write none.
    // Source of truth: the layout of docs/spec/data.md#postgresql, decoded here, and the copies the test made.
    #[tokio::test]
    async fn journal_row_until_acknowledged() {
        let db = TempDb::new().await;
        let relays = relays(&db, 3).await;
        let events = synthetic(60);
        let (earlier, now) = events.split_at(20);
        let mut w = db.writer().await;
        w.commit(&walk(1, earlier, &relays, 1_000)).await.unwrap();
        assert!(journal(&db).await.is_empty());

        // Epoch 2: new bodies, and a known copy of each earlier body (a sighting only).
        let mut epoch = walk(2, now, &relays, 2_000);
        for e in earlier {
            epoch.push(
                known_copy(e, relays[0], 1_796_860_900_000),
                Seen::Known { sig8: None },
            );
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        refuse(&db, "sightings").await;
        for _ in 0..2 {
            assert!(w.commit(&epoch).await.is_err());
            let rows = journal(&db).await;
            assert_eq!(rows.len(), 1);
            let (number, ins, n, entries) = &rows[0];
            assert_eq!((*number, *ins), (2, i32::from(SEAL_DAY)));
            assert_eq!(usize::try_from(*n).unwrap(), entries.len());
            assert_eq!(entries.len(), now.len() * relays.len());
            let entries: BTreeSet<Journaled> = entries.iter().copied().collect();
            assert_eq!(entries, walked(now, &relays));
        }
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 60);
        allow(&db, "sightings").await;
        w.commit(&epoch).await.unwrap();
        assert!(journal(&db).await.is_empty());
        // Sent again after its ack: the steps run again, and the row they write goes with the confirmation.
        w.commit(&epoch).await.unwrap();
        assert!(journal(&db).await.is_empty());

        // Epoch 3 has no body row; epoch 4 has bodies with provenance off. Both are held after `events` and
        // `sightings`, at `sessions`.
        let more = synthetic(80);
        let mut known = walk(3, &[], &relays, 3_000);
        for e in now {
            known.push(
                known_copy(e, relays[1], 1_796_860_900_000),
                Seen::Known { sig8: None },
            );
        }
        let off = walk_off(4, &more[60..], &relays, 4_000);
        refuse(&db, "sessions").await;
        for epoch in [&known, &off] {
            assert!(w.commit(epoch).await.is_err());
            assert!(journal(&db).await.is_empty(), "epoch {}", epoch.number());
        }
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 80);
        allow(&db, "sessions").await;
        w.commit(&known).await.unwrap();
        w.commit(&off).await.unwrap();
        assert!(journal(&db).await.is_empty());
    }

    // Property: `complete_journal` writes the sightings of the bodies that `events` holds, with the journaled `ins`,
    // relay, method and first_seen, one row per key at its earliest first_seen (the row holds one key twice), and none
    // of a body not stored; it returns per epoch the sightings written and the bodies not found, and the row is gone.
    // The same row completed again (a crash inside the completion) writes the same keys: `sightings FINAL` is equal.
    // It runs as the user `collect`, with its grants. Source of truth: the entries written here with SQL, and
    // docs/spec/collect.md#start-stop-crash, step 3.0.
    #[tokio::test]
    async fn complete_journal_writes_stored_bodies_only() {
        let db = TempDb::new().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(40);
        // The first 20 bodies are written by an epoch whose `sightings` step was refused: its own journal row goes, the
        // row of this test replaces it.
        refuse(&db, "sightings").await;
        assert!(
            db.writer()
                .await
                .commit(&walk(7, &events[..20], &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "sightings").await;
        assert_eq!(sightings_final(&db).await, []);
        db.postgres()
            .execute("DELETE FROM epoch_journal", &[])
            .await
            .unwrap();

        let ins = SEAL_DAY + 5;
        let mut entries: Vec<Journaled> = walked(&events, &relays)
            .into_iter()
            .map(|mut e| {
                e.6 += 7;
                e
            })
            .collect();
        // The first key twice, the copy with the later first_seen first.
        let mut late = entries[0];
        late.6 += 1_000;
        entries.insert(0, late);
        put_journal(&db, 7, i32::from(ins), &entries).await;
        let stored: Vec<Journaled> = entries
            .iter()
            .filter(|e| events[..20].iter().any(|b| b.id.0 == e.3))
            .copied()
            .collect();
        let want = sighting_rows(&stored, ins);
        assert_eq!(want.len(), 40);

        for run in 0..2 {
            let mut w = db.writer().await;
            let done = w.complete_journal().await.unwrap();
            assert_eq!(done.len(), 1, "run {run}");
            assert_eq!(
                (done[0].epoch, done[0].sightings, done[0].not_found),
                (7, 40, 20),
                "run {run}"
            );
            assert!(journal(&db).await.is_empty(), "run {run}");
            assert_eq!(sightings_final(&db).await, want, "run {run}");
            assert_eq!(sightings_without_event(&db).await, 0);
            put_journal(&db, 7, i32::from(ins), &entries).await;
        }
        db.postgres()
            .execute("DELETE FROM epoch_journal", &[])
            .await
            .unwrap();
        // With no row the completion reads one empty table and writes nothing.
        assert_eq!(db.writer().await.complete_journal().await.unwrap(), []);
        assert_eq!(sightings_final(&db).await, want);
    }

    // Property: a kill between the journal and the acknowledgement (the `batch` INSERT refused, then the writer
    // dropped) leaves the row with the sightings already written; the next writer's completion writes the same keys
    // again and deletes the row. Source of truth: `sightings FINAL` before and after, and the `batch` rows read by SQL.
    #[tokio::test]
    async fn crash_before_ack_completes_again() {
        let db = TempDb::new().await;
        let relays = relays(&db, 2).await;
        let events = synthetic(30);
        refuse(&db, "batch").await;
        assert!(
            db.writer()
                .await
                .commit(&walk(3, &events, &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "batch").await;
        let before = sightings_final(&db).await;
        assert_eq!(before.len(), 60);
        assert_eq!(journal(&db).await.len(), 1);

        let mut w = db.writer().await;
        let done = w.complete_journal().await.unwrap();
        assert_eq!(
            (done[0].epoch, done[0].sightings, done[0].not_found),
            (3, 60, 0)
        );
        assert_eq!(sightings_final(&db).await, before);
        assert!(journal(&db).await.is_empty());
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
    }

    // Property: a journal row that cannot be read is an error before any write, and every row stays: a count that
    // disagrees with its bytes, bytes that are not whole entries, a negative epoch, an `ins` above UInt16; each error
    // names the epoch of the row. A row with an entry of a relay that the registry does not hold is an error at that
    // row: the rows before it complete, it stays.
    // Source of truth: the rows written here with SQL, and `sightings` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn torn_journal_row_is_refused() {
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(2);
        let entries: Vec<Journaled> = walked(&events, &relays).into_iter().collect();
        let mut stray = entries[0];
        stray.4 = 999;
        let bytes = journal_bytes(&entries);
        // Epoch 1 is whole: nothing of it may be written while a later row is torn.
        put_journal(&db, 1, i32::from(SEAL_DAY), &entries).await;
        db.writer()
            .await
            .commit(&walk(9, &events, &relays, 1_000))
            .await
            .unwrap();
        db.clickhouse()
            .query("TRUNCATE TABLE sightings")
            .execute()
            .await
            .unwrap();
        let torn: [(i64, i32, i32, Vec<u8>, &str); 4] = [
            (11, i32::from(SEAL_DAY), 3, bytes.clone(), "epoch 11"),
            (
                12,
                i32::from(SEAL_DAY),
                2,
                bytes[..170].to_vec(),
                "epoch 12",
            ),
            (-5, i32::from(SEAL_DAY), 2, bytes.clone(), "epoch -5"),
            (13, 70_000, 2, bytes.clone(), "epoch 13"),
        ];
        for (epoch, ins, n, rows, named) in torn {
            db.postgres()
                .execute(
                    "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4)",
                    &[&epoch, &ins, &n, &rows],
                )
                .await
                .unwrap();
            let e = db.writer().await.complete_journal().await.unwrap_err();
            assert!(matches!(e, bigbrotr_store::Error::Postgres { .. }), "{e}");
            assert!(e.to_string().contains(named), "{e}");
            assert_eq!(e.exit_code(), 1);
            assert_eq!(journal_count(&db).await, 2);
            assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
            db.postgres()
                .execute("DELETE FROM epoch_journal WHERE epoch = $1", &[&epoch])
                .await
                .unwrap();
        }
        // A relay that the registry does not hold: the rows before it complete, its row stays.
        put_journal(&db, 14, i32::from(SEAL_DAY), &[stray]).await;
        let e = db.writer().await.complete_journal().await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::NoRelay { relay: 999 }),
            "{e}"
        );
        assert_eq!(
            journal(&db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
            [14]
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 2);
        assert_eq!(sightings_without_event(&db).await, 0);
    }

    async fn journal_count(db: &TempDb) -> i64 {
        pg_count(db, "SELECT count(*) FROM epoch_journal").await
    }

    // Property: a journal row of epoch n with no `batch` row n makes the next writer start above n, also when the
    // highest `batch` row is below it; with a `batch` row above the journal, above that. Source of truth: the epoch of
    // the first `Ack` of `chain::run`, and the rows written here.
    #[tokio::test]
    async fn epoch_number_above_journal() {
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(4);
        db.writer()
            .await
            .commit(&walk(2, &events[..1], &relays, 1_000))
            .await
            .unwrap();
        let entries: Vec<Journaled> = walked(&events[1..2], &relays).into_iter().collect();
        put_journal(&db, 9, i32::from(SEAL_DAY), &entries).await;
        for (want, copy_of) in [(10, &events[2]), (11, &events[3])] {
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let (acks, ack) = tokio::sync::watch::channel(None);
            let chain = tokio::spawn(bigbrotr_store::chain::run(rx, db.writer().await, acks));
            tx.send(Item::Copy(
                copy(copy_of, relays[0], 1_796_860_000_000),
                Seen::New,
                permit(),
            ))
            .await
            .unwrap();
            drop(tx);
            chain.await.unwrap().unwrap();
            assert_eq!(ack.borrow().unwrap().epoch, want);
            // The row of epoch 9 is not touched by the epochs above it.
            assert_eq!(journal(&db).await.len(), 1);
        }
    }

    // Property: a large `events` INSERT of the journaled bodies with the chain id of `events`, whose client died while
    // the server runs it, is stopped by the completion before it reads a key: when `complete_journal` returns, that
    // insert runs no more and `chain_inserts_running` reaches 0 with no new query of the writer, and every body in
    // `events` (some landed before the stop) has its sighting. Source of truth: `system.processes` as the admin user
    // (the insert by its text), the ids and the token read by SQL, and `events` and `sightings` read by SQL.
    #[tokio::test]
    async fn completion_waits_for_a_running_insert() {
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let id = chain_id(&db, "events", &token(&db).await);
        const ROWS: u64 = 20_000;
        // The keys of the insert below: SHA256 of the same strings, the same created_at.
        let pubkey: [u8; 32] = Sha256::digest(b"author").into();
        let entries: Vec<Journaled> = (0..ROWS)
            .map(|i| {
                let id: [u8; 32] = Sha256::digest(i.to_string()).into();
                let seen = 1_796_860_000_000 + i64::try_from(i).unwrap();
                (1, pubkey, 1_700_000_000 + i, id, relays[0].0, 1, seen)
            })
            .collect();
        put_journal(&db, 4, i32::from(SEAL_DAY), &entries).await;
        let ch = db.clickhouse_as("collect");
        let insert = tokio::spawn({
            let id = id.clone();
            async move {
                // One part per block of 100 rows, one block each 0.1 s: rows land while it runs.
                ch.query(&format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                     toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers({ROWS}) \
                     WHERE sleepEachRow(0.001) = 0 \
                     SETTINGS max_block_size = 100, min_insert_block_size_rows = 100, min_insert_block_size_bytes = 0"
                ))
                .with_setting("query_id", id)
                .execute()
                .await
            }
        });
        until_running(&db, &id, &insert).await;
        while ch_count(&db, "SELECT count() FROM events").await == 0 {}
        insert.abort();
        assert!(insert.await.unwrap_err().is_cancelled());
        assert_eq!(earlier_running(&db, &id).await, 1);

        let done = db.writer().await.complete_journal().await.unwrap();
        assert_eq!(running_insert(&db, &id).await, 0);
        let collect = db.store_as("collect").await;
        // The stop's own `SELECT 1` and the completion's inserts are listed until a moment after their answer (#1518):
        // they end with no new request of the writer.
        while collect.chain_inserts_running().await.unwrap() > 0 {}
        let landed = ch_count(&db, "SELECT count() FROM events").await;
        assert!(landed > 0 && landed < ROWS, "{landed} bodies landed");
        assert_eq!(
            (done[0].sightings, done[0].not_found),
            (landed, ROWS - landed)
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM events LEFT ANTI JOIN sightings USING id"
            )
            .await,
            0
        );
        assert_eq!(sightings_without_event(&db).await, 0);
        assert!(journal(&db).await.is_empty());
    }

    /// The insert with the id `id` that runs, by its text, as the admin user reads `system.processes`.
    async fn running_insert(db: &TempDb, id: &str) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'INSERT') = 1")
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    // Property: a writer of collect whose lock session ended while another process took the lock writes nothing more:
    // its commit of an epoch with bodies and its completion both end with `CollectLocked`, no body of that epoch is in
    // `events`, it writes no journal row, and its earlier cut epoch keeps its row and gets no sighting. Source of
    // truth: `pg_terminate_backend`, the lock taken here by a second store, and `events`, `sightings` and
    // `epoch_journal` read with SQL.
    #[tokio::test]
    async fn lost_lock_writes_nothing() {
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let events = synthetic(10);
        let collect = db.store_as("collect").await;
        let mut a = collect
            .collect_writer(collect.collect_lock().await.unwrap())
            .await
            .unwrap();
        refuse(&db, "sightings").await;
        assert!(
            a.commit(&walk(1, &events[..5], &relays, 1_000))
                .await
                .is_err()
        );
        allow(&db, "sightings").await;
        db.postgres()
            .query(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        let other = db.store_as("collect").await;
        let _held = other.collect_lock().await.unwrap();

        let e = a
            .commit(&walk(2, &events[5..], &relays, 2_000))
            .await
            .unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        let e = a.complete_journal().await.unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        assert_eq!(ch_count(&db, "SELECT uniqExact(id) FROM events").await, 5);
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
        assert_eq!(
            journal(&db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
            [1]
        );
    }

    /// The holders of the collect lock in the database of `db`: an ended session leaves the list when its backend exits,
    /// which is after `pg_terminate_backend` or the close of its client answers.
    async fn lock_holders(db: &TempDb) -> i64 {
        pg_count(
            db,
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .await
    }

    /// The writer of collect of a new process: the user `collect` with its grants, and the collect lock.
    async fn collect_process(db: &TempDb) -> (bigbrotr_store::Store, Writer) {
        let store = db.store_as("collect").await;
        let writer = store
            .collect_writer(store.collect_lock().await.unwrap())
            .await
            .unwrap();
        (store, writer)
    }

    /// The token of the collect fence, read with SQL.
    async fn fence_token(db: &TempDb) -> String {
        db.postgres()
            .query_one("SELECT token::text FROM collect_fence", &[])
            .await
            .unwrap()
            .get(0)
    }

    /// The answer of a stale writer A's commit after other writers took the lock and wrote a journal row of its epoch
    /// number. Each start wrote a new fence token, so A is `CollectFenced` and frees the lock on its new session
    /// (docs/spec/collect.md#collect-fence). With `token` (A's token, written back here, as no start had written
    /// one) the fence lets A through, and the journal row of the other writer is what refuses it: `CollectLocked`.
    async fn stale_refused(
        db: &TempDb,
        a: &mut Writer,
        epoch: &bigbrotr_store::writer::Epoch,
        token: Option<&str>,
    ) {
        if let Some(t) = token {
            db.postgres()
                .execute("UPDATE collect_fence SET token = $1::text::uuid", &[&t])
                .await
                .unwrap();
        }
        let e = a.commit(epoch).await.unwrap_err();
        if token.is_some() {
            assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        } else {
            assert!(matches!(e, bigbrotr_store::Error::CollectFenced), "{e}");
            // A took the lock again and freed it when it found the new token.
            assert_eq!(lock_holders(db).await, 0);
        }
    }

    /// Ends the process of `writer`, and returns when its backend has left the collect lock.
    async fn end_process(db: &TempDb, process: (bigbrotr_store::Store, Writer)) {
        drop(process);
        while lock_holders(db).await > 0 {
            tokio::task::yield_now().await;
        }
    }

    /// The epoch 2 of the stale writer A in the foreign-row tests: with a journal row of its own (`Bodies`), with none
    /// because it has no row at all (`Idle`, the epoch of an idle writer), or with none because its bodies have no
    /// sighting (`ProvenanceOff`).
    #[derive(Clone, Copy, Debug)]
    enum Stale {
        Bodies,
        Idle,
        ProvenanceOff,
    }

    impl Stale {
        fn epoch(self, events: &[Event], relays: &[RelayId]) -> Epoch {
            match self {
                Stale::Bodies => walk(2, events, relays, 3_000),
                Stale::Idle => testkit::epoch(2),
                Stale::ProvenanceOff => walk_off(2, events, relays, 3_000),
            }
        }
    }

    /// The foreign journal row of epoch 2 is whole, and the completion of a new process writes the sightings of its 4
    /// bodies with the journaled values and deletes it.
    async fn foreign_row_completes(db: &TempDb, foreign: &[(i64, i32, i32, Vec<Journaled>)]) {
        assert_eq!(journal(db).await, foreign);
        let mut c = collect_process(db).await;
        let done = c.1.complete_journal().await.unwrap();
        assert_eq!(
            done.iter()
                .map(|d| (d.epoch, d.sightings, d.not_found))
                .collect::<Vec<_>>(),
            [(2, 4, 0)]
        );
        assert!(journal(db).await.is_empty());
        let written = sightings_final(db).await;
        let ins = u16::try_from(foreign[0].1).unwrap();
        for s in sighting_rows(&foreign[0].3, ins) {
            assert!(written.contains(&s), "{s:?}");
        }
    }

    // Property: a writer that opened before another writer journaled an epoch of the number it is about to write never
    // replaces or deletes that row, whether its own epoch has a journal row, is the empty epoch of an idle writer, or
    // has bodies with no sighting: once the other writer has ended and the lock is free again, its commit of that
    // epoch is refused (`stale_refused`: by the fence, or by the foreign row when the fence lets it through), no body
    // of its epoch sent and no `batch` row, the foreign row stays whole, and the completion writes the sightings of
    // its bodies. Source of truth: `pg_terminate_backend`, the lock taken by a second store, and `events`,
    // `sightings`, `batch`, `epoch_journal` and `pg_locks` read with SQL.
    #[tokio::test]
    async fn stale_writer_keeps_a_foreign_journal_row() {
        for (stale, kept) in [Stale::Bodies, Stale::Idle, Stale::ProvenanceOff]
            .into_iter()
            .flat_map(|s| [(s, false), (s, true)])
        {
            let db = TempDb::new().await;
            let relays = relays(&db, 1).await;
            let events = synthetic(10);
            let mut a = collect_process(&db).await;
            let token = kept.then_some(fence_token(&db).await);
            a.1.commit(&walk(1, &events[..3], &relays, 1_000))
                .await
                .unwrap();
            db.postgres()
                .query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                     WHERE datname = current_database() AND pid <> pg_backend_pid()",
                    &[],
                )
                .await
                .unwrap();

            // B opens after A's epoch 1, so it numbers its first epoch 2, as A does.
            let mut b = collect_process(&db).await;
            refuse(&db, "sightings").await;
            assert!(
                b.1.commit(&walk(2, &events[3..7], &relays, 2_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            let foreign = journal(&db).await;
            assert_eq!(
                foreign.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
                [(2, 4)]
            );
            end_process(&db, b).await;

            stale_refused(
                &db,
                &mut a.1,
                &stale.epoch(&events[7..], &relays),
                token.as_deref(),
            )
            .await;
            if kept {
                // A took the lock again: the refusal is the journal row, not the lock.
                assert_eq!(lock_holders(&db).await, 1, "{stale:?}");
            }
            assert_eq!(
                ch_count(&db, "SELECT uniqExact(id) FROM events").await,
                7,
                "{stale:?}"
            );
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM batch").await,
                1,
                "{stale:?}"
            );
            end_process(&db, a).await;
            foreign_row_completes(&db, &foreign).await;
            assert_eq!(
                ch_count(
                    &db,
                    "SELECT count() FROM events LEFT ANTI JOIN sightings USING id"
                )
                .await,
                0,
                "{stale:?}"
            );
            assert_eq!(
                ch_count(&db, "SELECT count() FROM sightings FINAL").await,
                7,
                "{stale:?}"
            );
        }
    }

    // Property: a writer whose epoch transaction failed, and that sends only the transaction again, never deletes a
    // journal row of that epoch number that another writer wrote between its two tries, and does not acknowledge the
    // epoch: its retry is refused (`stale_refused`), there is no `batch` row of the epoch, the foreign row stays whole,
    // and the completion writes the sightings of its bodies. A's epoch has a journal row of its own, which the completion of
    // B took before C wrote a row of that number, or has none (the idle epoch, and bodies with no sighting). Source of
    // truth: the `batch` INSERT refused here, the processes B and C that take the lock after A's connection closed,
    // and `events`, `sightings`, `batch` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn transaction_retry_keeps_a_foreign_journal_row() {
        for (stale, kept) in [Stale::Bodies, Stale::Idle, Stale::ProvenanceOff]
            .into_iter()
            .flat_map(|s| [(s, false), (s, true)])
        {
            let db = TempDb::new().await;
            let relays = relays(&db, 1).await;
            let events = synthetic(10);
            let mut a = collect_process(&db).await;
            let token = kept.then_some(fence_token(&db).await);
            a.1.commit(&walk(1, &events[..3], &relays, 1_000))
                .await
                .unwrap();
            // Every ClickHouse step of A's epoch 2 is done, so its next try is the transaction alone. The failed
            // transaction closes A's connection, and with it the lock.
            let second = stale.epoch(&events[7..], &relays);
            let own = usize::from(matches!(stale, Stale::Bodies));
            refuse(&db, "batch").await;
            assert!(a.1.commit(&second).await.is_err());
            allow(&db, "batch").await;
            assert_eq!(journal(&db).await.len(), own, "{stale:?}");
            while lock_holders(&db).await > 0 {
                tokio::task::yield_now().await;
            }

            // B completes A's row, if there is one. It numbers above that row, so only C, which opens after the
            // completion, numbers its first epoch 2.
            let mut b = collect_process(&db).await;
            assert_eq!(
                b.1.complete_journal().await.unwrap().len(),
                own,
                "{stale:?}"
            );
            end_process(&db, b).await;
            let mut c = collect_process(&db).await;
            refuse(&db, "sightings").await;
            assert!(
                c.1.commit(&walk(2, &events[3..7], &relays, 2_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            let foreign = journal(&db).await;
            assert_eq!(
                foreign.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
                [(2, 4)]
            );
            end_process(&db, c).await;

            stale_refused(&db, &mut a.1, &second, token.as_deref()).await;
            assert_eq!(
                pg_count(&db, "SELECT max(epoch) FROM batch").await,
                1,
                "{stale:?}"
            );
            end_process(&db, a).await;
            foreign_row_completes(&db, &foreign).await;
        }
    }

    // Property: the completion deletes only the journal row that it read. A row of that epoch number whose content
    // changed after the read (another writer took the old row and wrote its own) stays, and the completion ends with
    // `CollectLocked`; a new completion takes the row that is there. Source of truth: a second PostgreSQL session
    // that holds the row locked until the completion waits at its delete (`pg_stat_activity`), changes the row and
    // commits; `epoch_journal` read with SQL.
    #[tokio::test]
    async fn completion_keeps_a_row_written_after_its_read() {
        let db = TempDb::new().await;
        let relays = relays(&db, 1).await;
        let entries: Vec<Journaled> = walked(&synthetic(4), &relays).into_iter().collect();
        put_journal(&db, 5, i32::from(SEAL_DAY), &entries).await;
        let (other, connection) =
            tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        other
            .batch_execute("BEGIN; SELECT 1 FROM epoch_journal WHERE epoch = 5 FOR UPDATE")
            .await
            .unwrap();
        let mut w = collect_process(&db).await;
        let replace = async {
            while pg_count(
                &db,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
                == 0
            {
                tokio::task::yield_now().await;
            }
            other
                .batch_execute("UPDATE epoch_journal SET ins = ins + 1 WHERE epoch = 5; COMMIT")
                .await
                .unwrap();
        };
        let (done, ()) = tokio::join!(w.1.complete_journal(), replace);
        let e = done.unwrap_err();
        assert!(matches!(e, bigbrotr_store::Error::CollectLocked), "{e}");
        assert_eq!(
            journal(&db).await,
            [(5, i32::from(SEAL_DAY) + 1, 4, entries)]
        );
        let done = w.1.complete_journal().await.unwrap();
        assert_eq!(
            done.iter()
                .map(|d| (d.epoch, d.sightings, d.not_found))
                .collect::<Vec<_>>(),
            [(5, 0, 4)]
        );
        assert!(journal(&db).await.is_empty());
    }

    // Property: a `prune --before` beside the completion leaves no sighting without its body and no body without its
    // sighting in the pruned month. Completed between the prune's steps 2 and 3 (the bodies still there), the
    // completion writes their sightings; the finish of the prune then pauses collect (it holds `prune_pause` and
    // writes a new fence token; that it removes nothing while the writer holds its lock is the property of
    // `ops::prune::pauses_collect`); once the writer stopped, step 3 drops the bodies and the end removes those
    // sightings. Completed after the prune, it finds no body and writes nothing. Source of truth: docs/spec/data.md#prune-restart and docs/spec/collect.md#prune-pause (the steps run after the writer
    // of collect has stopped), and `events`, `sightings`, `collect_fence` and `epoch_journal` read with SQL.
    #[tokio::test]
    async fn prune_beside_the_completion() {
        use bigbrotr_store::ops::Hooks;
        use bigbrotr_store::ops::prune::{self, History, Month};
        let month = Month::parse("2023-12").unwrap();
        for between in [true, false] {
            let db = TempDb::new().await;
            let relays = relays(&db, 2).await;
            let events = synthetic(20);
            refuse(&db, "sightings").await;
            assert!(
                db.writer()
                    .await
                    .commit(&walk(1, &events, &relays, 1_000))
                    .await
                    .is_err()
            );
            allow(&db, "sightings").await;
            // Collect is stopped while the prune starts: with the lock held its end would wait for an epoch.
            if between {
                prune::before_with(db.store(), month, History::LiveOnly, Hooks::killed(2))
                    .await
                    .unwrap();
            } else {
                prune::before(db.store(), month, History::LiveOnly, Some("2023-12"), false)
                    .await
                    .unwrap();
            }
            let collect = db.store_as("collect").await;
            let mut w = collect
                .collect_writer(collect.collect_lock().await.unwrap())
                .await
                .unwrap();
            let done = if between {
                let done = w.complete_journal().await.unwrap();
                let token = fence_token(&db).await;
                let store = db.store_as("bigbrotr").await;
                let mut run = tokio::spawn(async move { prune::finish_running(&store).await });
                let paused = async {
                    while !(prune::pause_held(db.store()).await.unwrap()
                        && fence_token(&db).await != token)
                    {}
                };
                tokio::select! {
                    r = tokio::time::timeout(Duration::from_secs(600), paused) => r.unwrap(),
                    r = &mut run => panic!("the finish ended beside a writer that holds its lock: {r:?}"),
                }
                // Collect closes its writer at the pause, which frees the lock.
                drop(w);
                assert_eq!(run.await.unwrap().unwrap().len(), 1);
                done
            } else {
                w.complete_journal().await.unwrap()
            };
            let (written, not_found) = if between { (40, 0) } else { (0, 20) };
            assert_eq!(
                (done[0].sightings, done[0].not_found),
                (written, not_found),
                "between {between}"
            );
            assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
            assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
            assert!(journal(&db).await.is_empty());
        }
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
    let db = TempDb::new().await;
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
    let chain = tokio::spawn(bigbrotr_store::chain::run(rx, writer, acks));
    let mut map = bigbrotr_store::dedupe::Map::new();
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
            Change::Keep,
        ))
        .await
        .unwrap();
    }
    drop(tx);
    chain.await.unwrap().unwrap();
    let last: Ack = ack.borrow().unwrap();
    assert_eq!(last.epoch, 1, "one epoch: {last:?}");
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
    let db = TempDb::new().await;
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

// Property: an epoch with provenance `off` that holds a sighting row, or a sample beside its final row, is refused
// before any step: an error, no row in either engine and no `batch` row, also when it is sent again (a retry after a
// kill); the writer then commits an epoch with provenance `off` and no sighting. Source of truth: docs/spec/collect.md#levels (no sighting with
// provenance `off`) and the rows read by SQL.
#[tokio::test]
async fn refuses_sighting_when_off() {
    let db = TempDb::new().await;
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
                    epoch: 1,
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
                epoch: 1,
                table: "samples",
                rows: 1
            }
        ),
        "{e}"
    );
    for table in [
        "events",
        "sightings",
        "sessions",
        "samples",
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
// (table `sightings`) or `Item::Sample` (table `samples`), in a release build too: the refusal is at intake, before any
// epoch holds the row. It never sends an epoch again, so collect exits 1, and no row of its open epoch is written in
// either engine. The same `Item::Announced` to a writer with provenance `all` is a `neg` sighting. Source of truth:
// docs/spec/collect.md#nip77 (with provenance `off`: no `neg` sightings, no samples), docs/spec/code.md#errors (a
// broken invariant is fatal: exit 1) and the rows read by SQL.
#[tokio::test]
async fn chain_refuses_per_relay_rows_when_off() {
    let db = TempDb::new().await;
    let served = relays(&db, 2).await;
    let ev = &synthetic(1)[0];
    let mut map = bigbrotr_store::dedupe::Map::new();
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
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, writer, acks));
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
                    epoch: 1,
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
    let chain = tokio::spawn(bigbrotr_store::chain::run(rx, db.writer().await, acks));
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
    let mut map = bigbrotr_store::dedupe::Map::new();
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
