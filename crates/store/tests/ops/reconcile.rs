//! `reconcile` (docs/spec/cli.md#short-commands, docs/spec/collect.md#start-stop-crash). The expected positions are
//! written by hand from the session rules of docs/spec/data.md#sessions; the invariants before and after a run are
//! those of `doctor` (docs/spec/cli.md#doctor), which must find the three that reconcile repairs at 0 after it.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, RelayId};
use bigbrotr_store::ops::doctor::Invariants;
use bigbrotr_store::ops::prune::{Args, History, Month};
use bigbrotr_store::ops::{OpsCmd, OpsReport, reconcile};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{SessionMethod, SessionRow};
use bigbrotr_store::{Store, StoreCmd};

use super::end_session;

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
        compared: 0,
        missing_known: 0,
    }
}

/// One acknowledged epoch with these session rows, as collect writes it.
async fn commit(db: &TempDb, sessions: Vec<SessionRow>) {
    let mut epoch = testkit::epoch(1);
    for s in sessions {
        epoch.push_session(s);
    }
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.writer().await.commit(&epoch).await.unwrap();
}

/// The lying disk: a cursor that PostgreSQL holds and no acknowledged row of ClickHouse justifies.
async fn set_pos(db: &TempDb, relay: RelayId, pos: i64) {
    db.postgres()
        .execute(
            "INSERT INTO cursor (relay, pos) VALUES ($1, $2) \
             ON CONFLICT (relay) DO UPDATE SET pos = EXCLUDED.pos",
            &[&i32::try_from(relay.0).unwrap(), &pos],
        )
        .await
        .unwrap();
}

/// The invariants that `bigbrotr doctor` finds on `db`.
async fn doctor(db: &TempDb) -> Invariants {
    match (OpsCmd::Doctor {
        full: false,
        strict: false,
        report: false,
        probe: false,
        facts: Default::default(),
    })
    .run(db.store())
    .await
    .unwrap()
    {
        OpsReport::Doctor(d) => d.invariants.unwrap(),
        other => panic!("not a doctor document: {other:?}"),
    }
}

/// The three invariants of doctor that reconcile repairs (docs/spec/cli.md#doctor), in the order of its document.
fn repaired(i: &Invariants) -> [u64; 3] {
    [
        i.cursors_beyond_acknowledged,
        i.relays_missing_in_clickhouse,
        i.identity_sequences_behind_data,
    ]
}

/// Property: a cursor after W moves back to W, and before the first acknowledged epoch to no position; one at W or
/// before it, and one with no position, do not move; no row is deleted, and a second run moves nothing. Doctor counts
/// the cursors that reconcile moves, one for one, and none after it. Source of truth: the positions below, from
/// docs/spec/flow.md#epoch by hand, and `bigbrotr doctor`.
#[tokio::test]
async fn cursors_move_back_to_w() {
    let db = TempDb::with_views().await;
    let r = relays(&db, 6).await;
    let store = db.store();
    let pos = async |relay: RelayId| store.cursor(relay).await.unwrap();
    set_pos(&db, r[0], 1).await;
    let first = reconcile::cursors(store).await.unwrap();
    assert_eq!((first.checked, first.moved_back), (1, 1));
    assert_eq!(pos(r[0]).await, None);

    commit(&db, Vec::new()).await;
    set_pos(&db, r[1], W_MS + 1).await;
    set_pos(&db, r[2], W_MS).await;
    set_pos(&db, r[3], W_MS - 1).await;
    set_pos(&db, r[4], i64::MAX).await;
    assert_eq!(repaired(&doctor(&db).await), [2, 0, 0], "r1 and r4");

    let all = reconcile::cursors(store).await.unwrap();
    assert_eq!((all.checked, all.moved_back), (4, 2));
    assert_eq!(pos(r[0]).await, None);
    for back in &r[1..3] {
        assert_eq!(pos(*back).await, Some(W_MS));
    }
    assert_eq!(pos(r[3]).await, Some(W_MS - 1));
    assert_eq!(pos(r[4]).await, Some(W_MS));
    assert_eq!(repaired(&doctor(&db).await), [0, 0, 0]);
    let rows: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM cursor", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 5, "no cursor row is deleted");

    let again = reconcile::cursors(store).await.unwrap();
    assert_eq!((again.checked, again.moved_back), (4, 0));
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

/// Property: a relay copy deleted from ClickHouse is copied back from the registry, equal in every column; a copy that
/// PostgreSQL lost comes back into the registry with its id, URL, host id and identity columns, and an import pseudo
/// relay (host 0) with no host; a copy whose URL has another id in PostgreSQL is
/// reported and changes nothing; each sequence set at or below the highest id moves just above it, so the next relay,
/// host and session ids are new; no row count of any table falls; doctor then finds no relay missing and no sequence behind;
/// a second run copies and moves nothing. Source of truth: the planted rows, and `bigbrotr doctor`.
#[tokio::test]
async fn relays_and_sequences() {
    let db = TempDb::with_views().await;
    let r = relays(&db, 3).await;
    let mut ids = db.writer().await.session_ids();
    let mut sessions = Vec::new();
    for &relay in &r {
        let id = ids.next().await.unwrap().0;
        sessions.push(session(
            id,
            relay,
            SessionMethod::Req,
            Status::Ok,
            (100, 200),
        ));
    }
    commit(&db, sessions).await;

    let ch = db.clickhouse();
    let copy_of = async |id: u32| -> String {
        ch.query("SELECT formatRow('TSV', *) FROM relays FINAL WHERE id = ?")
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    };
    let deleted = copy_of(r[1].0).await;
    ch.query("DELETE FROM relays WHERE id = ?")
        .bind(r[1].0)
        .execute()
        .await
        .unwrap();
    // Copies of relays that the registry lost: one new URL with a host PostgreSQL does not know, one with the URL of
    // r0 under another id, one whose host id is the host of r0 in PostgreSQL under another name, and an import pseudo
    // relay, which has no host.
    let host_of_r0: i32 = db
        .postgres()
        .query_one(
            "SELECT host FROM relay WHERE id = $1",
            &[&i32::try_from(r[0].0).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    ch.query(
        "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
         VALUES (500, 'wss://lost.example.com', 'clearnet', 400, 1, 0, '2026-12-01 10:00:00.250', 'seed'), \
                (501, 'wss://relay0.example.com', 'clearnet', 401, 1, 0, '2026-12-01 10:00:00', 'seed'), \
                (502, 'wss://taken.example.com', 'clearnet', ?, 1, 0, '2026-12-01 10:00:00', 'seed'), \
                (503, 'wss://import.example.com', 'import', 0, 1, 1, '2026-12-01 10:00:00', 'import:1')",
    )
    .bind(host_of_r0)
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
    // The next relay id is the highest id held (503, below): one more is no longer enough.
    for (sequence, next) in [("relay_id_seq", 503), ("host_id_seq", 1), ("session_id", 1)] {
        db.postgres()
            .execute(&format!("SELECT setval('{sequence}', {next}, false)"), &[])
            .await
            .unwrap();
    }
    assert_eq!(
        repaired(&doctor(&db).await),
        [0, 1, 2],
        "r1 has no copy; the relay and session sequences are behind"
    );
    let before = counts(&db).await;

    let doc = reconcile::run(db.store()).await.unwrap();
    assert_eq!(
        (
            doc.relays.to_clickhouse,
            doc.relays.to_postgres,
            doc.relays.conflicts.clone()
        ),
        (1, 2, vec![501, 502])
    );

    assert_eq!(copy_of(r[1].0).await, deleted);
    let row = db
        .postgres()
        .query_one(
            "SELECT r.url, r.host, h.name, r.network, r.discovered_source, \
                    (extract(epoch FROM r.discovered_at) * 1000)::bigint, r.secret_path, r.norm_version \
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
    assert!(!row.get::<_, bool>(6));
    assert_eq!(row.get::<_, i16>(7), 1);
    let import = db
        .postgres()
        .query_one(
            "SELECT url, host, network, secret_path, discovered_source FROM relay WHERE id = 503",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(import.get::<_, &str>(0), "wss://import.example.com");
    assert_eq!(import.get::<_, Option<i32>>(1), None);
    assert_eq!(import.get::<_, &str>(2), "import");
    assert!(import.get::<_, bool>(3));
    assert_eq!(import.get::<_, &str>(4), "import:1");
    let conflicts: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM relay WHERE id IN (501, 502)", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(conflicts, 0);

    // Each just above the highest id that either engine holds: relay 503 (both), host 401 (the copy of 501), session
    // 7,654,321, whose value 7,654 gives the ids 7,654,000 to 7,654,999.
    let moves: Vec<(&str, i64, i64)> = doc
        .sequences
        .iter()
        .map(|s| (s.name.as_str(), s.from, s.to))
        .collect();
    assert_eq!(
        moves,
        [("relay", 503, 504), ("host", 1, 402), ("session", 1, 7_655)]
    );
    // The next ids, for real.
    assert_eq!(next(&db, "relay_id_seq").await, 504);
    assert_eq!(next(&db, "host_id_seq").await, 402);
    assert_eq!(next(&db, "session_id").await, 7_655);
    let new = db
        .store()
        .relay_id(&canonical("wss://new.example.com").unwrap(), "operator")
        .await
        .unwrap();
    assert!(new.0 > 503, "{new:?}");
    let session = db.writer().await.session_ids().next().await.unwrap();
    assert!(session.0 > 7_654_321, "{session:?}");
    assert_eq!(repaired(&doctor(&db).await), [0, 0, 0]);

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
    assert_eq!(again.relays.conflicts, [501, 502]);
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
        "SELECT relay || ' ' || coalesce(pos::text, '-') FROM cursor ORDER BY 1",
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
    let db = TempDb::with_views().await;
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
    set_pos(&db, r[0], 900).await;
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

/// Property (#1574): a store whose PostgreSQL session ended, as a restart of PostgreSQL ends every session, runs each
/// operations command at the first call after the end: `reconcile`, `doctor`, `scrub`, `prune` and collect's start
/// repair, each one after an end of its own (hostile; the start of maintain: `prune::restart_after_crash`), and two
/// commands at once after one end (race: one opens the new connection, the other takes it). With PostgreSQL
/// unreachable (restricted: nothing listens), the command fails with exit 1 and names postgres. Source of truth: the
/// answers of the commands, the end of the session as PostgreSQL gives it (57P01), and docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn ended_session_opens_again() {
    let db = TempDb::with_views().await;
    let plan = Args {
        before: Month::parse("2020-01").ok(),
        import: None,
        provenance: false,
        kinds: None,
        marked: false,
        to: None,
        author: None,
        id: None,
        dry_run: true,
        confirm: None,
        since: Some(History::LiveOnly),
        sightings: None,
        stores: None,
    };
    for cmd in [
        OpsCmd::Reconcile,
        OpsCmd::Doctor {
            full: false,
            strict: false,
            report: false,
            probe: false,
            facts: Default::default(),
        },
        OpsCmd::Scrub { sample: None },
        OpsCmd::Prune(plan),
    ] {
        end_session(&db).await;
        let name = format!("{cmd:?}");
        if let Err(e) = cmd.run(db.store()).await {
            panic!("{name}: {e}");
        }
    }
    end_session(&db).await;
    reconcile::cursors(db.store()).await.unwrap();

    end_session(&db).await;
    let (a, b) = tokio::join!(
        StoreCmd::Ops(OpsCmd::Reconcile).run(db.store()),
        StoreCmd::Ops(OpsCmd::Scrub { sample: None }).run(db.store())
    );
    assert!(a.is_ok() && b.is_ok(), "{a:?} {b:?}");

    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let (scheme_user, address) = pg.rsplit_once('@').unwrap();
    let address = address.split_once('/').unwrap().0;
    let relay = Relay::start(address.parse().unwrap());
    let store = Store::connect(
        &format!("{}/{}", ch.trim_end_matches('/'), db.name()),
        &format!("{scheme_user}@127.0.0.1:{}/{}", relay.port, db.name()),
    )
    .await
    .unwrap();
    relay.stop();
    let Err(e) = StoreCmd::Ops(OpsCmd::Reconcile).run(&store).await else {
        panic!("reconcile ran with PostgreSQL unreachable");
    };
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().starts_with("postgres: "), "{e}");
}
