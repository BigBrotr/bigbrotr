//! `reconcile` (docs/spec/cli.md#short-commands, docs/spec/collect.md#start-stop-crash). The expected positions are
//! written by hand from the session rules of docs/spec/data.md#sessions; the invariants after a run are the queries
//! of `doctor` (docs/spec/data.md#write-chain), written here.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, RelayId};
use bigbrotr_store::ops::{OpsCmd, reconcile};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{CursorMove, SessionMethod, SessionRow, Stream};
use bigbrotr_store::{Store, StoreCmd};

/// 2026-12-09 23:59:59.900 UTC: the seal of the epoch of `commit`.
const SEAL_MS: i64 = 1_796_860_799_900;
/// The W of that epoch: 5 min before the seal.
const W_MS: i64 = SEAL_MS - 300_000;

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// `n` relays in the registry of `db`.
async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// A session row of `relay` over the written window `[t_from, t_to)`, closed at W unless `open`.
fn session(
    id: u64,
    relay: RelayId,
    method: SessionMethod,
    status: Status,
    window: (u64, u64),
) -> SessionRow {
    SessionRow {
        id: bigbrotr_core::SessionId(id),
        relay,
        access: Access::Anon,
        method,
        filter: "{}".to_owned(),
        t_from: window.0,
        t_to: window.1,
        started_ms: W_MS - 60_000,
        ended_ms: if status == Status::Open { 0 } else { W_MS },
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 1,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: true,
        status,
    }
}

/// One acknowledged epoch with these session rows and cursor moves, as collect writes it.
async fn commit(db: &TempDb, sessions: Vec<SessionRow>, cursors: Vec<CursorMove>) {
    let mut epoch = testkit::epoch(1);
    for s in sessions {
        epoch.push_session(s);
    }
    for c in cursors {
        epoch.push_cursor(c);
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
}

fn history(relay: RelayId, pos: i64) -> CursorMove {
    CursorMove {
        relay,
        stream: Stream::History,
        pos,
    }
}

/// The lying disk: a cursor that PostgreSQL holds and no acknowledged row of ClickHouse justifies.
async fn set_pos(db: &TempDb, relay: RelayId, stream: Stream, pos: i64) {
    db.postgres()
        .execute(
            "INSERT INTO cursor (relay, stream, pos) VALUES ($1, $2, $3) \
             ON CONFLICT (relay, stream) DO UPDATE SET pos = EXCLUDED.pos",
            &[&i32::try_from(relay.0).unwrap(), &stream.as_str(), &pos],
        )
        .await
        .unwrap();
}

/// `cursors_beyond_acknowledged` of doctor: a live cursor after W, or a history cursor that no closed `req` or `neg`
/// session of its relay reaches (`t_from` at or below it).
async fn cursors_beyond(db: &TempDb) -> usize {
    let w: i64 = db
        .postgres()
        .query_one(
            "SELECT coalesce((extract(epoch FROM max(w)) * 1000)::bigint, 0) FROM batch WHERE writer = 'collect'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let reached: BTreeMap<u32, u64> = db
        .clickhouse()
        .query(
            "SELECT relay, min(t_from) FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND status != 'open' GROUP BY relay",
        )
        .fetch_all::<(u32, u64)>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    let rows = db
        .postgres()
        .query(
            "SELECT relay, stream, pos FROM cursor WHERE pos IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    rows.iter()
        .filter(|r| {
            let (relay, stream, pos): (i32, &str, i64) = (r.get(0), r.get(1), r.get(2));
            match stream {
                "live" => pos > w,
                _ => reached
                    .get(&u32::try_from(relay).unwrap())
                    .is_none_or(|t| i128::from(*t) > i128::from(pos)),
            }
        })
        .count()
}

/// Property: a history cursor below every window that the closed sessions of its relay wrote moves up to the nearest
/// `t_from` above it, or to no position with no window above; a cursor inside a window does not move; an `open` row
/// and an empty window prove nothing; a live cursor after W moves to W; the relays argument limits the run; a second
/// run moves nothing. Source of truth: the positions below, from docs/spec/data.md#sessions by hand, and the cursor
/// query of doctor.
#[tokio::test]
async fn cursor_moves_back_to_sessions() {
    let db = TempDb::new().await;
    let r = relays(&db, 6).await;
    let mut ids = SessionIds::default();
    let mut id = Vec::new();
    for _ in 0..7 {
        id.push(ids.next(db.store()).await.unwrap().0);
    }
    let (req, neg) = (SessionMethod::Req, SessionMethod::Neg);
    let sessions = vec![
        // r0: its cursor stands at the t_from of its last session: correct.
        session(id[0], r[0], req, Status::Ok, (1_000, 2_000)),
        // r1: the walk reached 1,500.
        session(id[1], r[1], req, Status::Ok, (1_500, 2_500)),
        // r2: two windows with a gap between them; the lower one ended interrupted at the point reached.
        session(id[2], r[2], req, Status::Ok, (300, 400)),
        session(id[3], r[2], req, Status::Interrupted, (100, 200)),
        // r3: an open row over everything, and a refused row that covers nothing (t_from = t_to).
        session(id[4], r[3], req, Status::Open, (0, 5_000)),
        session(id[5], r[3], req, Status::Refused, (800, 800)),
        session(id[6], r[3], neg, Status::Ok, (3_000, 4_000)),
    ];
    let cursors = vec![
        history(r[0], 1_000),
        history(r[1], 1_500),
        history(r[2], 100),
        history(r[3], 3_000),
    ];
    commit(&db, sessions, cursors).await;
    // The record lost what justified these positions, or never held it.
    set_pos(&db, r[1], Stream::History, 900).await;
    set_pos(&db, r[2], Stream::History, 250).await;
    set_pos(&db, r[3], Stream::History, 700).await;
    set_pos(&db, r[4], Stream::History, 700).await;
    set_pos(&db, r[5], Stream::Live, W_MS + 5_000).await;
    set_pos(&db, r[0], Stream::Live, W_MS - 1).await;
    assert_eq!(
        cursors_beyond(&db).await,
        4,
        "r1, r3, r4 and the live cursor of r5"
    );

    // collect's start repair: only the relays it names.
    let only = reconcile::cursors(db.store(), Some(&[r[1]])).await.unwrap();
    assert_eq!((only.checked, only.back.len()), (1, 1));
    assert_eq!(
        (only.back[0].relay, only.back[0].from, only.back[0].to),
        (r[1], 900, Some(1_500))
    );

    let all = reconcile::cursors(db.store(), None).await.unwrap();
    assert_eq!(all.checked, 7);
    let store = db.store();
    let pos = |relay: RelayId, stream| async move { store.cursor(relay, stream).await.unwrap() };
    assert_eq!(pos(r[0], Stream::History).await, Some(1_000));
    assert_eq!(pos(r[1], Stream::History).await, Some(1_500));
    assert_eq!(pos(r[2], Stream::History).await, Some(300));
    assert_eq!(pos(r[3], Stream::History).await, Some(3_000));
    assert_eq!(pos(r[4], Stream::History).await, None);
    assert_eq!(pos(r[5], Stream::Live).await, Some(W_MS));
    assert_eq!(pos(r[0], Stream::Live).await, Some(W_MS - 1));
    assert_eq!(all.back.len(), 4, "{:?}", all.back);
    assert_eq!(cursors_beyond(&db).await, 0);
    let rows: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM cursor", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 7, "no cursor row is deleted");

    let again = reconcile::cursors(db.store(), None).await.unwrap();
    assert_eq!((again.checked, again.back.len()), (6, 0));
}

/// The rows of every table of both engines; ClickHouse counts with FINAL, so that a background merge of repeated keys
/// between two counts is no loss.
async fn counts(db: &TempDb) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let tables: Vec<String> = db
        .clickhouse()
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree'")
        .fetch_all()
        .await
        .unwrap();
    for t in tables {
        let n: u64 = db
            .clickhouse()
            .query(&format!("SELECT count() FROM {t} SETTINGS final = 1"))
            .fetch_one()
            .await
            .unwrap();
        out.insert(format!("clickhouse.{t}"), n);
    }
    let tables = db
        .postgres()
        .query(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public'",
            &[],
        )
        .await
        .unwrap();
    for t in tables {
        let t: String = t.get(0);
        let n: i64 = db
            .postgres()
            .query_one(&format!("SELECT count(*) FROM {t}"), &[])
            .await
            .unwrap()
            .get(0);
        out.insert(format!("postgres.{t}"), u64::try_from(n).unwrap());
    }
    out
}

/// The next value of a PostgreSQL sequence.
async fn next(db: &TempDb, sequence: &str) -> i64 {
    db.postgres()
        .query_one(
            &format!(
                "SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM {sequence}"
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// Property: a relay copy deleted from ClickHouse is copied back from the registry; a copy that PostgreSQL lost
/// comes back into the registry with its id, URL and host id; a copy whose URL has another id in PostgreSQL is
/// reported and changes nothing; each sequence set below the highest id moves above it, so the next relay, host and
/// session ids are new; no row count of any table falls; a second run copies and moves nothing. Source of truth: the
/// planted rows, and the relay and sequence queries of doctor written here.
#[tokio::test]
async fn relays_and_sequences() {
    let db = TempDb::new().await;
    let r = relays(&db, 3).await;
    let mut ids = SessionIds::default();
    let mut sessions = Vec::new();
    for &relay in &r {
        let id = ids.next(db.store()).await.unwrap().0;
        sessions.push(session(
            id,
            relay,
            SessionMethod::Req,
            Status::Ok,
            (100, 200),
        ));
    }
    commit(&db, sessions, Vec::new()).await;

    let ch = db.clickhouse();
    ch.query("DELETE FROM relays WHERE id = ?")
        .bind(r[1].0)
        .execute()
        .await
        .unwrap();
    // Copies of relays that the registry lost: one new URL with a host PostgreSQL does not know, one with the URL of
    // r0 under another id.
    ch.query(
        "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
         VALUES (500, 'wss://lost.example.com', 'clearnet', 400, 1, 0, '2026-12-01 10:00:00.250', 'seed'), \
                (501, 'wss://relay0.example.com', 'clearnet', 401, 1, 0, '2026-12-01 10:00:00', 'seed')",
    )
    .execute()
    .await
    .unwrap();
    ch.query(
        "INSERT INTO sessions (id, relay, method, status, ended) VALUES (7654321, ?, 'live', 'ok', now64(3))",
    )
    .bind(r[0].0)
    .execute()
    .await
    .unwrap();
    for sequence in ["relay_id_seq", "host_id_seq", "session_id"] {
        db.postgres()
            .execute(&format!("SELECT setval('{sequence}', 1, false)"), &[])
            .await
            .unwrap();
    }
    let missing_in_ch: u64 = ch
        .query(
            "SELECT uniqExact(relay) FROM (SELECT relay FROM sightings UNION ALL SELECT relay FROM sessions) \
             WHERE relay NOT IN (SELECT id FROM relays)",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(missing_in_ch, 1);
    let before = counts(&db).await;

    let doc = reconcile::run(db.store()).await.unwrap();
    assert_eq!(
        (
            doc.relays.to_clickhouse,
            doc.relays.to_postgres,
            doc.relays.conflicts.clone()
        ),
        (1, 1, vec![501])
    );

    let copy: (String, u32) = ch
        .query("SELECT url, host FROM relays FINAL WHERE id = ?")
        .bind(r[1].0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copy.0, "wss://relay1.example.com");
    let row = db
        .postgres()
        .query_one(
            "SELECT r.url, r.host, h.name, r.network, r.discovered_source, \
                    (extract(epoch FROM r.discovered_at) * 1000)::bigint \
             FROM relay r JOIN host h ON h.id = r.host WHERE r.id = 500",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), "wss://lost.example.com");
    assert_eq!(row.get::<_, i32>(1), 400);
    assert_eq!(row.get::<_, &str>(2), "lost.example.com");
    assert_eq!(row.get::<_, &str>(3), "clearnet");
    assert_eq!(row.get::<_, &str>(4), "seed");
    assert_eq!(row.get::<_, i64>(5), 1_796_119_200_250);
    let urls_of_501: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM relay WHERE id = 501", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(urls_of_501, 0);

    // identity_sequences_behind_data of doctor, and the next ids for real.
    assert!(next(&db, "relay_id_seq").await > 501);
    assert!(next(&db, "host_id_seq").await > 401);
    assert!(next(&db, "session_id").await * 1_000 > 7_654_321);
    let new = db
        .store()
        .relay_id(&canonical("wss://new.example.com").unwrap(), "operator")
        .await
        .unwrap();
    assert!(new.0 > 501, "{new:?}");
    let session = SessionIds::default().next(db.store()).await.unwrap();
    assert!(session.0 > 7_654_321, "{session:?}");
    let missing_in_ch: u64 = ch
        .query(
            "SELECT uniqExact(relay) FROM (SELECT relay FROM sightings UNION ALL SELECT relay FROM sessions) \
             WHERE relay NOT IN (SELECT id FROM relays)",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(missing_in_ch, 0);

    let after = counts(&db).await;
    for (table, n) in &before {
        assert!(
            after[table] >= *n,
            "{table}: {n} rows before, {} after",
            after[table]
        );
    }

    // The relay of the new URL above has a registry row and no copy yet: the writer copies it at its first row, and
    // a run copies it now.
    let again = reconcile::run(db.store()).await.unwrap();
    assert_eq!(
        (again.relays.to_clickhouse, again.relays.to_postgres),
        (1, 0)
    );
    assert_eq!(again.relays.conflicts, [501]);
    assert!(again.sequences.is_empty(), "{:?}", again.sequences);
    let third = reconcile::run(db.store()).await.unwrap();
    assert_eq!(
        (third.relays.to_clickhouse, third.relays.to_postgres),
        (0, 0)
    );
}

/// A TCP relay to an engine, on a port of its own, that can stop: an engine that stops answering, for one store.
struct Relay {
    port: u16,
    stopped: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
    accept: JoinHandle<()>,
}

impl Relay {
    fn start(target: SocketAddr) -> Relay {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let open: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        let (stop, streams) = (stopped.clone(), open.clone());
        let accept = std::thread::spawn(move || {
            for client in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let client = client.unwrap();
                let engine = TcpStream::connect(target).unwrap();
                streams
                    .lock()
                    .unwrap()
                    .extend([client.try_clone().unwrap(), engine.try_clone().unwrap()]);
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), engine.try_clone().unwrap()),
                    (engine, client),
                ] {
                    std::thread::spawn(move || {
                        let mut buf = [0u8; 16_384];
                        while let Ok(n) = from.read(&mut buf) {
                            if n == 0 || to.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        Relay {
            port,
            stopped,
            open,
            accept,
        }
    }

    /// Closes every connection and the port: the next request finds nothing listening.
    fn stop(self) {
        self.stopped.store(true, Ordering::SeqCst);
        for s in self.open.lock().unwrap().iter() {
            let _ = s.shutdown(Shutdown::Both);
        }
        // Wakes the accept loop, which then drops the listener.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        self.accept.join().unwrap();
    }
}

/// The PostgreSQL facts that reconcile may change: the cursors, the relay rows, the next value of each sequence.
async fn coordination(db: &TempDb) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT relay || ' ' || stream || ' ' || coalesce(pos::text, '-') FROM cursor ORDER BY 1",
        "SELECT id || ' ' || url || ' ' || coalesce(host::text, '-') FROM relay ORDER BY 1",
        "SELECT 'relay ' || CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM relay_id_seq",
        "SELECT 'session ' || CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM session_id",
    ] {
        for row in db.postgres().query(sql, &[]).await.unwrap() {
            out.push(row.get(0));
        }
    }
    out
}

/// Property: with ClickHouse stopped, the command fails with the error of the engine that names it, exit code 1, and
/// leaves PostgreSQL as it was, although its cursors, relays and sequences all need a repair. Source of truth:
/// docs/spec/cli.md#short-commands (exit 1 when an engine is unreachable) and the PostgreSQL rows read before.
#[tokio::test]
async fn engine_down_exits_1() {
    let db = TempDb::new().await;
    let r = relays(&db, 2).await;
    db.clickhouse()
        .query(
            "INSERT INTO sessions (id, relay, method, status, t_from, t_to, ended) \
             VALUES (2000, ?, 'req', 'ok', 1500, 2500, now64(3)), (3000, ?, 'req', 'ok', 1500, 2500, now64(3))",
        )
        .bind(r[0].0)
        .bind(r[1].0)
        .execute()
        .await
        .unwrap();
    set_pos(&db, r[0], Stream::History, 900).await;
    db.postgres()
        .batch_execute("SELECT setval('relay_id_seq', 1, false)")
        .await
        .unwrap();
    let before = coordination(&db).await;

    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let (scheme_user, address) = ch.trim_end_matches('/').rsplit_once('@').unwrap();
    let relay = Relay::start(address.parse().unwrap());
    let store = Store::connect(
        &format!("{scheme_user}@127.0.0.1:{}/{}", relay.port, db.name()),
        &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
    )
    .await
    .unwrap();
    relay.stop();

    let Err(e) = StoreCmd::Ops(OpsCmd::Reconcile).run(&store).await else {
        panic!("reconcile ran with ClickHouse stopped");
    };
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().starts_with("clickhouse: "), "{e}");
    drop(store);
    assert_eq!(coordination(&db).await, before);
}
