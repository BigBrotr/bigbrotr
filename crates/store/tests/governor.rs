//! The governor on real engines: what a look finds is in its row, and an engine that does not answer proves nothing. What it
//! says for each look is a table beside it (`src/governor/tests.rs`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_store::Store;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{self as gov, Governor, InMemory, Limits, State};
use bigbrotr_store::metrics::{self, StoreMetrics};
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Guard, History, Live};
use bigbrotr_store::pg::rows::{refetch, role_status};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::{MonthCount, Received};
use bigbrotr_store::writer::Lane;
use prometheus_client::registry::Registry;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const MB: u64 = 1_000_000;
const GB: u64 = 1_000 * MB;
/// A `disk_free_min` of 0: no free space is under a guard.
const FREE: DiskFreeMin = DiskFreeMin::Bytes(0);
/// 2026-12-13 12:00 UTC, in seconds: 19 days left in December, today included.
const DEC_13_NOON: u64 = 20_800 * 86_400 + 43_200;

/// The governor of a collect under `disk_free_min`, and the channel of its summary.
fn under(disk_free_min: DiskFreeMin, metrics: StoreMetrics) -> (Governor, watch::Sender<Value>) {
    let limits = Limits {
        disk_free_min,
        transfer_per_month: 0,
    };
    let (collect, told) = watch::channel(Value::Null);
    (
        Governor::new(limits, Received::default(), told, metrics),
        collect,
    )
}

/// The governor of a collect with `transfer_per_month`, and the counters of its sockets.
fn with_cap(transfer_per_month: u64) -> (Governor, Received) {
    let limits = Limits {
        disk_free_min: FREE,
        transfer_per_month,
    };
    let (received, told) = (Received::default(), watch::channel(Value::Null).1);
    let g = Governor::new(limits, received.clone(), told, StoreMetrics::default());
    (g, received)
}

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

/// The row after a tick at `at` s.
async fn tick(g: &mut Governor, db: &TempDb, at: u64) -> row::Governor {
    g.tick(db.store(), time(at)).await.unwrap();
    read(db).await.unwrap()
}

async fn read(db: &TempDb) -> Option<row::Governor> {
    row::read(db.postgres()).await.unwrap()
}

async fn sql(db: &TempDb, sql: &str) {
    db.clickhouse().query(sql).execute().await.unwrap();
}

/// ClickHouse answers nothing of this database any more.
async fn no_engine(db: &TempDb) {
    sql(db, &format!("DROP DATABASE {} SYNC", db.name())).await;
}

/// The table `flood`, which merges nothing.
async fn flood(db: &TempDb) {
    sql(
        db,
        "CREATE TABLE flood (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple()",
    )
    .await;
    sql(db, "SYSTEM STOP MERGES flood").await;
}

/// `n` parts more in the one partition of `flood`: a part for each block of one row.
async fn parts(db: &TempDb, n: u64) {
    sql(
        db,
        &format!(
            "INSERT INTO flood SELECT number FROM numbers({n}) SETTINGS max_block_size = 1, \
             max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0"
        ),
    )
    .await;
}

fn text(registry: &Registry) -> String {
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, registry).unwrap();
    text
}

/// A row written at `at` with `bulk`.
fn row_at(at: SystemTime, bulk: Bulk) -> row::Governor {
    row::Governor {
        at,
        history: History::Goes,
        history_since: at,
        live: Live::Reading,
        bulk,
        guard: Guard::None,
        parts: None,
        rejected: 0,
        disk_free: 0,
        wanted: 0,
        stages: serde_json::json!({}),
    }
}

// Property: the parts of the engine, one for each block that the test inserted, are in the row and in the metric; above 600
// history waits for them, and the row says since when; merged into one, it goes on.
#[tokio::test]
async fn history_waits_for_the_parts() {
    let db = TempDb::new().await;
    flood(&db).await;
    let mut registry = Registry::default();
    let (mut g, _collect) = under(FREE, metrics::register(&mut registry));
    let now = |r: &row::Governor| (r.history, r.history_since, r.bulk);
    let r = tick(&mut g, &db, 1_000).await;
    assert_eq!(now(&r), (History::Goes, time(1_000), Bulk::MayStart));
    parts(&db, 601).await;
    for at in [1_010, 1_020] {
        let r = tick(&mut g, &db, at).await;
        assert_eq!(now(&r), (History::Parts, time(1_010), Bulk::Pause));
        assert_eq!((r.at, r.parts), (time(at), Some(601)));
        assert_eq!((r.live, r.guard), (Live::Reading, Guard::None));
    }
    let said = text(&registry);
    for line in [
        "bb_store_parts_max{table=\"flood\"} 601\n",
        "bb_store_history_goes 0\n",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    sql(&db, "SYSTEM START MERGES flood").await;
    sql(&db, "OPTIMIZE TABLE flood FINAL").await;
    let r = tick(&mut g, &db, 1_030).await;
    assert_eq!(now(&r), (History::Goes, time(1_030), Bulk::MayStart));
    assert!(text(&registry).contains("bb_store_history_goes 1\n"));
    db.between_free_reads(async || {
        let r = tick(&mut g, &db, 1_040).await;
        (u64::try_from(r.disk_free).unwrap(), ())
    })
    .await;
}

// Property: a ClickHouse that does not answer proves no room: history waits for it, no number of the row is made up, and
// collect is not ready and says why. Before the first answer there is no row, so nobody takes an unread disk as a fact.
#[tokio::test]
async fn an_engine_that_does_not_answer_proves_nothing() {
    let db = TempDb::new().await;
    let metrics = StoreMetrics::default();
    let (mut g, _collect) = under(FREE, metrics.clone());
    let known = tick(&mut g, &db, 2_000).await;
    assert_eq!(metrics.engines.answer(), Ok(()));
    no_engine(&db).await;
    let r = tick(&mut g, &db, 2_010).await;
    assert_eq!((r.history, r.bulk), (History::Engine, Bulk::Pause));
    assert_eq!((r.at, r.parts), (time(2_010), None));
    assert_eq!(r.disk_free, known.disk_free, "the last read, not 0");
    let why = metrics.engines.answer().unwrap_err();
    assert!(why.starts_with("ClickHouse refused a statement: "), "{why}");

    let pg = db.postgres();
    pg.execute("DELETE FROM governor", &[]).await.unwrap();
    let (mut new, _collect) = under(FREE, StoreMetrics::default());
    let state = new.tick(db.store(), time(2_020)).await.unwrap();
    assert_eq!(state, State::START);
    assert_eq!(read(&db).await, None);
}

// Property: a tick whose row PostgreSQL refuses makes collect not ready at once, with that reason, and still says what it
// decided, as the disk waits for no row; the next row that it takes makes collect ready again.
#[tokio::test]
async fn a_refused_row_is_not_ready() {
    let db = TempDb::new().await;
    let metrics = StoreMetrics::default();
    let (mut g, _collect) = under(DiskFreeMin::Bytes(1 << 60), metrics.clone());
    db.refuse_insert_postgres("governor").await;
    assert!(g.tick(db.store(), time(2_000)).await.is_err());
    assert_eq!(g.state().live(), Live::Closed);
    let why = metrics.engines.answer().unwrap_err();
    assert!(why.starts_with("PostgreSQL "), "{why}");
    db.allow_insert_postgres("governor").await;
    tick(&mut g, &db, 2_010).await;
    assert_eq!(metrics.engines.answer(), Ok(()));
}

// Property: a ClickHouse that takes each request and never answers holds no tick: the row, the heartbeat of collect, is
// written with its time and says that history waits for the engine. The proxy of this test holds the requests when told.
#[tokio::test]
async fn a_held_engine_holds_no_tick() {
    let db = TempDb::new().await;
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (user, address) = ch.trim_end_matches('/').rsplit_once('@').unwrap();
    let (port, hold) = held_proxy(address.to_owned()).await;
    let url = format!("{user}@127.0.0.1:{port}/{}", db.name());
    let store = Store::connect(&url, &db.postgres_url()).await.unwrap();
    let (mut g, _collect) = under(FREE, StoreMetrics::default());
    g.tick(&store, time(5_000)).await.unwrap();
    hold.send_replace(true);
    let tick = g.tick(&store, time(5_010));
    tokio::time::timeout(Duration::from_secs(60), tick)
        .await
        .expect("ClickHouse holds the tick")
        .unwrap();
    let r = read(&db).await.unwrap();
    assert_eq!((r.at, r.history), (time(5_010), History::Engine));
}

/// A proxy of `address` that passes its bytes, and the ends of its connections, while the channel says `false`: its
/// port. ClickHouse closes an idle connection after some time, and an engine that hangs does not.
async fn held_proxy(address: String) -> (u16, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (hold, held) = watch::channel(false);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = TcpStream::connect(&address).await.unwrap();
            let (from_client, to_client) = client.into_split();
            let (from_server, to_server) = server.into_split();
            tokio::spawn(pass(from_client, to_server, held.clone()));
            tokio::spawn(pass(from_server, to_client, held.clone()));
        }
    });
    (port, hold)
}

async fn pass(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, mut held: watch::Receiver<bool>) {
    let mut bytes = vec![0; 1 << 16];
    while let Ok(n) = from.read(&mut bytes).await
        && n > 0
    {
        if held.wait_for(|h| !h).await.is_err() || to.write_all(&bytes[..n]).await.is_err() {
            return;
        }
    }
    let _ = held.wait_for(|h| !h).await;
}

// Property: `wanted` of the row and `bb_store_wanted_ids` are the ids in the memory of collect with the rows of
// `refetch`, and `stages.store.wanted_max` what that memory holds with the same rows. A full memory
// stops no history. A job that ticks while collect is stopped counts the rows of `refetch`
// alone and keeps the last most.
#[tokio::test]
async fn wanted_counts_both_places() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let rows: Vec<_> = [1, 2, 3]
        .map(|n| refetch::Row {
            id: [n; 32],
            relays: vec![1, 2],
        })
        .into();
    refetch::insert(pg, 7, &rows).await.unwrap();
    let of_row = |r: row::Governor| (r.wanted, r.stages["store"]["wanted_max"].as_u64());
    let memory = Arc::new(std::sync::Mutex::new(InMemory::default()));
    let mut registry = Registry::default();
    let (g, _collect) = under(FREE, metrics::register(&mut registry));
    let says = Arc::clone(&memory);
    let mut g = g.with_wanted(move || *says.lock().unwrap());
    assert_eq!(of_row(tick(&mut g, &db, 1_000).await), (3, Some(3)));

    let full = InMemory {
        ids: 9_000,
        most: 9_000,
    };
    *memory.lock().unwrap() = full;
    let r = tick(&mut g, &db, 1_010).await;
    assert_eq!(r.history, History::Goes);
    assert_eq!(of_row(r), (9_003, Some(9_003)));
    assert!(text(&registry).contains("bb_store_wanted_ids 9003\n"));
    drop(g);

    gov::go_ahead(db.store(), FREE).await;
    assert_eq!(of_row(read(&db).await.unwrap()), (3, Some(9_003)));
}

// Property: a live lag past three times its target takes the go-ahead from every job, in the row that they ask, and says
// so, until live is back at the target; below that, and then, the jobs have it, for the rule of the engine went on beside
// the wait: its word is what a job gets that gives live no way. With no collect there is no live to wait for, whatever
// its last row says.
#[tokio::test]
async fn a_late_live_takes_the_go_ahead() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (mut g, told) = under(FREE, StoreMetrics::default());
    for (lag_s, waits) in [
        (Some(10.0), false),
        (Some(15.0), false),
        (Some(15.1), true),
        (Some(300.0), true),
        (Some(10.0), true),
        (Some(5.0), false),
        (Some(16.0), true),
        (None, false),
    ] {
        let part = serde_json::json!({ "at_ms": 7, "lag": { "live_p95_s": lag_s } });
        told.send_replace(part);
        let state = g.tick(db.store(), SystemTime::now()).await.unwrap();
        assert_eq!(state.bulk, Bulk::MayStart, "of the engine alone");
        let row = read(&db).await.unwrap();
        let want = if waits { Bulk::Pause } else { Bulk::MayStart };
        assert_eq!(row.bulk, want, "{lag_s:?}");
        assert_eq!(gov::go_ahead(db.store(), FREE).await, want, "{lag_s:?}");
        let beside = gov::go_ahead_beside_live(db.store(), FREE).await;
        assert_eq!(beside, Bulk::MayStart, "{lag_s:?}");
        assert_eq!(gov::gives_way(db.store()).await, waits, "{lag_s:?}");
    }
    let late = serde_json::json!({ "at_ms": 7, "lag": { "live_p95_s": 16.0 } });
    told.send_replace(late);
    g.tick(db.store(), SystemTime::now()).await.unwrap();
    assert!(gov::gives_way(db.store()).await);
    drop(collect);
    while db.store().collect_locked().await.unwrap() {}
    assert!(!gov::gives_way(db.store()).await);
}

// Property: a row of collect is a go-ahead for 30 s, on either side of the clock.
#[test]
fn a_row_is_fresh_for_30_s() {
    let (s, ms) = (Duration::from_secs, Duration::from_millis);
    let at = time(DEC_13_NOON);
    for (now, bulk, want) in [
        (at + s(30), Bulk::MayStart, Bulk::MayStart),
        (at + s(30) + ms(1), Bulk::MayStart, Bulk::Pause),
        (at - s(30), Bulk::MayStart, Bulk::MayStart),
        (at - s(30) - ms(1), Bulk::MayStart, Bulk::Pause),
        (at + s(5), Bulk::Days, Bulk::Days),
        (at + s(5), Bulk::Stop, Bulk::Stop),
    ] {
        let got = gov::go_ahead_at(Some(&row_at(at, bulk)), now);
        assert_eq!(got, want, "{bulk:?} at {now:?}");
    }
    assert_eq!(gov::go_ahead_at(None, at), Bulk::Pause);
}

// Property: while collect runs a job asks its row and looks at nothing itself: no row and one of an hour ago or ahead are no
// go-ahead, though a look of its own would give one; a fresh one is taken as it is.
#[tokio::test]
async fn beside_collect_a_job_asks_its_row() {
    let db = TempDb::new().await;
    let _collect = db.store().collect_lock().await.unwrap();
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(read(&db).await, None, "no look");
    let hour = Duration::from_secs(3_600);
    for (at, bulk, want) in [
        (SystemTime::now() - hour, Bulk::MayStart, Bulk::Pause),
        (SystemTime::now() + hour, Bulk::MayStart, Bulk::Pause),
        (SystemTime::now(), Bulk::Stop, Bulk::Stop),
    ] {
        let row = row_at(at, bulk);
        row::upsert(db.postgres(), &row).await.unwrap();
        let written = read(&db).await;
        assert_eq!(gov::go_ahead(db.store(), FREE).await, want, "{at:?}");
        assert_eq!(read(&db).await, written, "no look");
    }
}

// Property: with no collect a job looks itself and writes what it saw: each disk guard holds it, also over a fresh
// `may_start` that a collect left, and so do 301 parts; of history it keeps what the row said, which goes on up to 600.
#[tokio::test]
async fn without_collect_a_job_looks_itself() {
    let db = TempDb::new().await;
    flood(&db).await;
    let start = SystemTime::now();
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::MayStart);
    let first = read(&db).await.unwrap();
    assert!(first.at >= start);
    assert_eq!(first.stages.get("collect"), None);

    // 1/9 of the free space lies between it and each guard, far more than the other tests write meanwhile.
    let free = disk::volume(db.store()).await.unwrap().free;
    for (min, bulk, guard) in [
        (free / 3 * 2, Bulk::Days, Guard::History),
        (free.saturating_mul(2), Bulk::Stop, Guard::Collection),
    ] {
        let left = row_at(SystemTime::now(), Bulk::MayStart);
        row::upsert(db.postgres(), &left).await.unwrap();
        assert_eq!(
            gov::go_ahead(db.store(), DiskFreeMin::Bytes(min)).await,
            bulk
        );
        let r = read(&db).await.unwrap();
        assert_eq!((r.bulk, r.guard, r.history), (bulk, guard, History::Disk));
    }

    let goes = row_at(SystemTime::now(), Bulk::MayStart);
    row::upsert(db.postgres(), &goes).await.unwrap();
    for (more, all, history) in [(301, 301, History::Goes), (300, 601, History::Parts)] {
        parts(&db, more).await;
        assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
        let r = read(&db).await.unwrap();
        assert_eq!((r.parts, r.history), (Some(all), history));
    }
}

// Property: with no session on the collect lock, a tick whose row PostgreSQL refuses, and a tick that
// cannot read ClickHouse, give no go-ahead (`pause`) and leave the row as it was: no reader takes the result of a tick
// that is not in the row, or an unread engine, as a go-ahead.
#[tokio::test]
async fn go_ahead_alone_needs_its_row() {
    let db = TempDb::new().await;
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::MayStart);
    let written = read(&db).await;
    db.refuse_insert_postgres("governor").await;
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(read(&db).await, written);
    db.allow_insert_postgres("governor").await;

    no_engine(&db).await;
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(read(&db).await, written);
}

// Property: a tick without collect after a row of collect keeps the `collect` part of that row, by SQL, and makes the
// rest of the row new: its time, its `store` part, and no `commit_limit_ms`, which only the writer of collect has.
#[tokio::test]
async fn alone_tick_keeps_collect_part() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let live = metrics::LaneLabel::of(Lane::Live);
    m.epoch_commit_limit_seconds.get_or_create(&live).set(5.0);
    let (mut g, told) = under(FREE, m);
    let part = serde_json::json!({"at_ms": 7, "relays": {"collected": 3}});
    told.send_replace(part.clone());
    g.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(
        (&s["collect"], &s["store"]["commit_limit_ms"]),
        (&part, &serde_json::json!(5_000))
    );

    gov::go_ahead(db.store(), FREE).await;
    let r = read(&db).await.unwrap();
    assert!(r.at > time(DEC_13_NOON), "{:?}", r.at);
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(s["collect"], part);
    assert!(
        s["store"].get("tables_bytes").is_some() && s["store"].get("commit_limit_ms").is_none(),
        "{s}"
    );
}

/// `disk_free_min_bytes` and `largest_partition` of `stages.store` of the row, by SQL.
async fn thresholds_of_row(db: &TempDb) -> (serde_json::Value, Option<serde_json::Value>) {
    let store = stages_by_sql(db).await.unwrap()["store"].clone();
    (
        store["disk_free_min_bytes"].clone(),
        store.get("largest_partition").cloned(),
    )
}

// Property: every governor tick writes the `disk_free_min` it uses into `stages.store`, and with `"auto"` the partition
// that value follows: the largest one of a partitioned table of the policy `record`, not a larger one of a derived or
// an unpartitioned table. A tick that cannot read the engine writes the last value again. Race: a prune between two
// ticks of collect, with the refusal that maintain wrote from the same `"auto"`, leaves the value as it is and names no
// partition; the next tick of collect names it again. Restricted: on an engine where maintain never wrote the refusal
// a prune reads 0, and its tick, which holds no guard, keeps the value of the row; with no row before it, or a row whose
// value is no size, it writes 0, never no key. A 0 of collect's own governor (a file with "0GB") is written as it is.
// On a disk under the value the row says that the engine refuses nothing, as after a removal that took the refusal off or
// with a value that is new and above the free space, and has no key for it else.
#[tokio::test]
async fn row_carries_disk_free_min() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for (table, partition, policy, rows) in [
        ("grow", "x % 2", "record", 2_000),
        ("side", "x % 2", "derived", 4_000),
        ("flat", "tuple()", "record", 4_000),
    ] {
        ch.query(&format!(
            "CREATE TABLE {table} (x UInt64, s String) ENGINE = MergeTree PARTITION BY {partition} ORDER BY x \
             SETTINGS storage_policy = '{policy}'"
        ))
        .execute()
        .await
        .unwrap();
        ch.query(&format!(
            "INSERT INTO {table} SELECT 1, randomString(1000) FROM numbers({rows})"
        ))
        .execute()
        .await
        .unwrap();
    }
    stop_merges(&db).await;
    let bytes: u64 = ch
        .query(
            "SELECT sum(bytes_on_disk) FROM system.parts \
             WHERE active AND database = currentDatabase() AND table = 'grow' AND partition = '1'",
        )
        .fetch_one()
        .await
        .unwrap();
    let floor = serde_json::json!(10 * GB);
    let largest = serde_json::json!({"table": "grow", "partition": "1", "bytes": bytes});
    let governor = |min| under(min, StoreMetrics::default());

    let (mut collect, _w) = governor(DiskFreeMin::Auto);
    collect.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    let written = (floor.clone(), Some(largest));
    assert_eq!(thresholds_of_row(&db).await, written);

    // The refusal as a prune reads it: the setting of a record table.
    let refusal = async || -> u64 {
        ch.query(
            "SELECT toUInt64OrZero(extract(engine_full, 'min_free_disk_bytes_to_perform_insert = ([0-9]+)')) \
             FROM system.tables WHERE database = currentDatabase() AND name = 'events'",
        )
        .fetch_one()
        .await
        .unwrap()
    };
    assert_eq!(refusal().await, 0, "no maintain ran on this database");
    disk::apply_engine_setting(db.store(), DiskFreeMin::Auto)
        .await
        .unwrap();
    gov::go_ahead(db.store(), DiskFreeMin::Bytes(refusal().await)).await;
    assert_eq!(thresholds_of_row(&db).await, (floor.clone(), None));
    collect
        .tick(db.store(), time(DEC_13_NOON + 10))
        .await
        .unwrap();
    assert_eq!(thresholds_of_row(&db).await, written);

    // A value that no engine of this test has: every guard of it is above the free space.
    let high = 1_u64 << 60;
    let (mut sized, _w) = governor(DiskFreeMin::Bytes(high));
    let role = db.store_as("collect").await;
    for (refusal, off) in [(high, None), (0, Some(true.into())), (1, Some(true.into()))] {
        db.refuse_inserts_under(refusal).await;
        sized.tick(&role, time(DEC_13_NOON)).await.unwrap();
        assert_eq!(thresholds_of_row(&db).await, (high.into(), None));
        let store = &stages_by_sql(&db).await.unwrap()["store"];
        assert_eq!(store.get("refusal_off"), off.as_ref());
    }
    gov::go_ahead(db.store(), FREE).await;
    assert_eq!(thresholds_of_row(&db).await, (high.into(), None));
    let r = read(&db).await.unwrap();
    assert_eq!(r.guard, Guard::None, "a prune with no refusal has no guard");
    let (mut zero, _w) = governor(FREE);
    zero.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    assert_eq!(thresholds_of_row(&db).await, (0.into(), None));

    db.postgres()
        .execute("DELETE FROM governor", &[])
        .await
        .unwrap();
    gov::go_ahead(db.store(), FREE).await;
    assert_eq!(thresholds_of_row(&db).await, (0.into(), None), "no row");
    for odd in [
        r#"{"store": {"disk_free_min_bytes": "7"}}"#,
        r#"{"store": {"disk_free_min_bytes": -7}}"#,
        r#"{"store": {"disk_free_min_bytes": 7.5}}"#,
        r#"{"store": {"disk_free_min_bytes": null}}"#,
        r#"{"store": [7]}"#,
        r#"{}"#,
        r#"[7]"#,
        "null",
    ] {
        db.postgres()
            .execute("UPDATE governor SET stages = $1::text::jsonb", &[&odd])
            .await
            .unwrap();
        gov::go_ahead(db.store(), FREE).await;
        assert_eq!(thresholds_of_row(&db).await, (0.into(), None), "{odd}");
    }

    no_engine(&db).await;
    collect
        .tick(db.store(), time(DEC_13_NOON + 20))
        .await
        .unwrap();
    assert_eq!(thresholds_of_row(&db).await, written, "an unread engine");
}

/// The `transfer` object of `r`.
fn month(r: &row::Governor) -> MonthCount {
    serde_json::from_value(r.stages["transfer"].clone()).unwrap()
}

// Property: what the census received in the month, which it counts in its own row, counts in the month once, over the ticks and
// a restart of collect: the two together stop history at the cap. Bytes of the month before count nowhere.
#[tokio::test]
async fn the_census_counts_in_the_month() {
    let db = TempDb::new().await;
    let cap = 1_000 * MB;
    let census = async |day: u64, used: u64| {
        let count = MonthCount {
            day,
            used,
            ..MonthCount::default()
        };
        let fields = serde_json::json!({ "transfer": count });
        let row = role_status::RoleStatus {
            role: role_status::Role::Census,
            at: time(DEC_13_NOON),
            state: role_status::State::Running,
            since: time(DEC_13_NOON),
            fields: fields.as_object().unwrap().clone(),
        };
        role_status::upsert(db.postgres(), &row).await.unwrap();
    };
    let (mut g, received) = with_cap(cap);
    received.history(5 * MB);
    let mut t = DEC_13_NOON;
    let (december, november) = (20_800, 20_780);
    for (row, used) in [
        (None, 5),
        (Some((november, 700)), 5),
        (Some((december, 30)), 35),
        (None, 35),
        (Some((december, 31)), 36),
    ] {
        if let Some((day, mb)) = row {
            census(day, mb * MB).await;
        }
        let r = tick(&mut g, &db, t).await;
        assert_eq!(month(&r).used, used * MB, "{row:?}");
        t += 10;
    }
    let (mut g, _received) = with_cap(cap);
    let r = tick(&mut g, &db, t).await;
    assert_eq!((month(&r).used, r.history), (36 * MB, History::Goes));

    census(december, 995 * MB).await;
    let r = tick(&mut g, &db, t + 300).await;
    assert_eq!((month(&r).used, r.history), (cap, History::Traffic));
}

// Property: the bytes of the sockets count in the month of the row. History that used what the day gives it waits, and the
// row says since when; a restart keeps the bytes and the wait; the next UTC day gives a new part, and history goes on. The
// numbers, by hand: 1.9 GB planned, 19 days left and no live yesterday give 100 MB a day.
#[tokio::test]
async fn the_traffic_of_a_day_survives_a_restart() {
    let db = TempDb::new().await;
    // 99% of it is 1,900 MB.
    let cap = 1_919_191_919;
    let (mut g, received) = with_cap(cap);
    received.live(7 * MB);
    let r = tick(&mut g, &db, DEC_13_NOON).await;
    let m = month(&r);
    assert_eq!(
        (m.day, m.quota(cap), m.used, m.live_today),
        (20_800, 100 * MB, 7 * MB, 7 * MB)
    );
    assert_eq!(r.history, History::Goes);

    received.history(100 * MB);
    let r = tick(&mut g, &db, DEC_13_NOON + 10).await;
    let waits = (History::Traffic, time(DEC_13_NOON + 10));
    assert_eq!((r.history, r.history_since), waits);
    assert_eq!(r.bulk, Bulk::MayStart, "no job waits for traffic");
    assert_eq!(r.stages["store"]["quota_used"], true);
    assert_eq!(month(&r).used, 107 * MB);

    let (mut g, received) = with_cap(cap);
    received.live(3 * MB);
    let r = tick(&mut g, &db, DEC_13_NOON + 20).await;
    assert_eq!(r.history, History::Traffic);
    let m = month(&r);
    assert_eq!(
        (m.used, m.history_today, m.live_today),
        (110 * MB, 100 * MB, 10 * MB)
    );

    // Dec 14: (1,900 − 110) ÷ 18 − 10 = 89.44 MB.
    let r = tick(&mut g, &db, 20_801 * 86_400 + 10).await;
    let m = month(&r);
    assert_eq!(
        (
            m.day,
            m.used,
            m.history_today,
            m.live_last_day,
            m.quota(cap)
        ),
        (20_801, 110 * MB, 0, 10 * MB, 1_790 * MB / 18 - 10 * MB)
    );
    assert_eq!(r.history, History::Goes);
    assert_eq!(r.stages["store"].get("quota_used"), None);
}

/// The `stages` column of the governor row as JSON text by SQL, parsed here, or `None` when the column is NULL.
async fn stages_by_sql(db: &TempDb) -> Option<serde_json::Value> {
    let text: Option<String> = db
        .postgres()
        .query_one("SELECT stages::text FROM governor", &[])
        .await
        .unwrap()
        .get(0);
    text.map(|t| serde_json::from_str(&t).unwrap())
}

/// Stops the merges of every table of the database: the active parts stay those that the tick read.
async fn stop_merges(db: &TempDb) {
    let ch = db.clickhouse();
    let tables: Vec<String> = ch
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree'")
        .fetch_all()
        .await
        .unwrap();
    for table in tables {
        ch.query(&format!("SYSTEM STOP MERGES `{table}`"))
            .execute()
            .await
            .unwrap();
    }
}

// Property: a value sent on `collect` is `stages.collect` of the next row by SQL, also the last value sent before the
// sender drops; a tick with a `null` value, the ticks after the sender drops and the tick of a new governor (a restart)
// keep it, and the row is new at each; a first row from a `null` value has `stages` not NULL with `transfer` and
// `store` and no `collect` key. `stages.store` holds the sum of `bytes_on_disk` of the active parts of the tables of
// the storage policy `record` (an unpartitioned one too, never a derived one), the size of the volume, by SQL, and the
// `disk_free_min` of the governor;
// `stages.transfer` keeps the month across the restart. Hostile rows: a `stages` that is a JSON string `"collect"` or
// `null` is replaced whole, never NULL, and a restart on it starts a new month; a `collect` part of 1 MB with other
// keys keeps the part and drops the rest.
#[tokio::test]
async fn row_carries_collect_part() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    stop_merges(&db).await;
    for i in 0..2 {
        ch.query(&format!(
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd')"
        ))
        .execute()
        .await
        .unwrap();
    }
    ch.query("INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) VALUES (1, repeat('a', 32), 1, repeat('b', 32), 'full', 1)")
        .execute()
        .await
        .unwrap();
    // `config_log` is a record table with no partition key, as `sessions` and `relays`; `tags` is derived; the
    // `created_at` of the event is in the partition of every month before 2020, whole and in the past.
    ch.query("INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (1, repeat('a', 32), 'all', '{}')")
        .execute()
        .await
        .unwrap();
    let (events, tables): (u64, u64) = ch
        .query(
            "SELECT sumIf(bytes_on_disk, table = 'events'), sum(bytes_on_disk) \
             FROM system.parts WHERE database = currentDatabase() AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    assert!(events > 0 && tables > events, "{events} {tables}");
    let of_each: Vec<(String, u64, u64)> = ch
        .query(
            "SELECT table, sum(rows), sum(bytes_on_disk) AS bytes FROM system.parts \
             WHERE database = currentDatabase() AND active GROUP BY table ORDER BY bytes DESC, table",
        )
        .fetch_all()
        .await
        .unwrap();
    let volume: u64 = ch
        .query(
            "SELECT argMin(total_space, free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ('record', 'derived'))",
        )
        .fetch_one()
        .await
        .unwrap();

    let limits = Limits {
        disk_free_min: FREE,
        transfer_per_month: 0,
    };
    let of = |received: &Received| {
        let (told, collect) = watch::channel(Value::Null);
        let g = Governor::new(limits, received.clone(), collect, StoreMetrics::default());
        (g, told)
    };
    let received = Received::default();
    let (mut g, told) = of(&received);
    // A first row from a `null` value.
    received.live(7 * MB);
    g.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert!(s.get("collect").is_none(), "{s}");
    assert_eq!(
        s["store"],
        serde_json::json!({"tables_bytes": tables, "volume_bytes": volume, "disk_free_min_bytes": 0, "wanted_max": 0,
            "most_parts": {"table": "tags", "partition": "0"}, "tables": of_each,
            "months": {"count": 1, "events_bytes": events, "copies_bytes": 0,
                       "oldest": [{"month": "before 2020", "events_bytes": events, "copies_bytes": 0}]}})
    );
    assert_eq!(month(&read(&db).await.unwrap()).used, 7 * MB);

    let v1 = serde_json::json!({"at_ms": 1, "relays": {"collected": 3}, "history": null});
    told.send_replace(v1.clone());
    g.tick(db.store(), time(DEC_13_NOON + 10)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v1);
    told.send_replace(Value::Null);
    g.tick(db.store(), time(DEC_13_NOON + 20)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v1);
    let v2 = serde_json::json!({"at_ms": 2});
    told.send_replace(v2.clone());
    g.tick(db.store(), time(DEC_13_NOON + 30)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v2);
    // The last value before the sender drops, sent after the last tick, is written at the next tick.
    let v3 = serde_json::json!({"at_ms": 3});
    told.send_replace(v3.clone());
    drop(told);
    g.tick(db.store(), time(DEC_13_NOON + 40)).await.unwrap();
    let r = read(&db).await.unwrap();
    assert_eq!((r.at, &r.stages["collect"]), (time(DEC_13_NOON + 40), &v3));
    g.tick(db.store(), time(DEC_13_NOON + 45)).await.unwrap();
    let r = read(&db).await.unwrap();
    assert_eq!((r.at, &r.stages["collect"]), (time(DEC_13_NOON + 45), &v3));

    // A restart: a new governor, whose collect has sent nothing yet.
    let received = Received::default();
    let (mut g, _told) = of(&received);
    received.live(3 * MB);
    g.tick(db.store(), time(DEC_13_NOON + 50)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(s["collect"], v3);
    assert_eq!(s["store"]["tables_bytes"], tables);
    assert_eq!(month(&read(&db).await.unwrap()).used, 10 * MB);

    // A first row again: the row deleted, the value `null`.
    db.postgres()
        .execute("DELETE FROM governor", &[])
        .await
        .unwrap();
    g.tick(db.store(), time(DEC_13_NOON + 60)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert!(
        s.get("collect").is_none() && s.get("transfer").is_some() && s.get("store").is_some(),
        "{s}"
    );

    // Hostile `stages`.
    for odd in ["\"collect\"", "null", "[\"collect\"]"] {
        db.postgres()
            .execute("UPDATE governor SET stages = $1::text::jsonb", &[&odd])
            .await
            .unwrap();
        let (mut g, _told) = of(&Received::default());
        g.tick(db.store(), time(DEC_13_NOON + 70)).await.unwrap();
        let s = stages_by_sql(&db).await.unwrap();
        assert!(s.get("collect").is_none(), "{odd}: {s}");
        assert_eq!(
            month(&read(&db).await.unwrap()).used,
            0,
            "{odd}: a new month"
        );
    }
    let big = serde_json::json!({"rows": "x".repeat(1 << 20)});
    let stored = serde_json::json!({"collect": big, "junk": 1});
    db.postgres()
        .execute(
            "UPDATE governor SET stages = $1::text::jsonb",
            &[&stored.to_string()],
        )
        .await
        .unwrap();
    g.tick(db.store(), time(DEC_13_NOON + 80)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(s["collect"], big);
    assert!(
        s.get("junk").is_none() && s.get("transfer").is_some(),
        "{s}"
    );
}

/// The inserts that the engine refused since its start, for too many parts and for free disk.
async fn refused(db: &TempDb) -> u64 {
    let sql = "SELECT e.parts + r.disk FROM \
        (SELECT sumIf(value, event = 'RejectedInserts') AS parts FROM system.events) AS e CROSS JOIN \
        (SELECT sumIf(value, name = 'NOT_ENOUGH_SPACE' AND remote = 0) AS disk FROM system.errors) AS r";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

// Property: an insert that ClickHouse refuses, for too many parts (code 252) or for free disk (243), counts in the row of the
// next tick, which has all since the start of the engine, and in the metric, which has those since the first tick. The
// other tests on the engine have inserts refused too, so each lies between what the test saw around the ticks. The governor asks as
// the user `collect`, with its rights.
#[tokio::test]
async fn refused_inserts_are_counted() {
    let db = TempDb::new().await;
    for (table, of) in [
        (
            "no_space",
            "min_free_disk_bytes_to_perform_insert = 18446744073709551615",
        ),
        (
            "full",
            "parts_to_throw_insert = 1, parts_to_delay_insert = 1",
        ),
    ] {
        let create =
            format!("CREATE TABLE {table} (x UInt64) ENGINE = MergeTree ORDER BY x SETTINGS {of}");
        sql(&db, &create).await;
    }
    sql(&db, "SYSTEM STOP MERGES full").await;
    sql(&db, "INSERT INTO full VALUES (0)").await;
    let mut registry = Registry::default();
    let (mut g, _collect) = under(FREE, metrics::register(&mut registry));
    let collect = db.store_as("collect").await;
    let mut looks = Vec::new();
    for at in [DEC_13_NOON, DEC_13_NOON + 10] {
        let before = refused(&db).await;
        g.tick(&collect, time(at)).await.unwrap();
        looks.push((before, read(&db).await.unwrap(), refused(&db).await));
        for (table, code, n) in [("no_space", "Code: 243", 3), ("full", "Code: 252", 2)] {
            for _ in 0..n {
                let insert = db
                    .clickhouse()
                    .query(&format!("INSERT INTO {table} VALUES (1)"));
                let e = insert.execute().await.unwrap_err();
                assert!(e.to_string().contains(code), "{e}");
            }
        }
    }
    let [(b0, first, a0), (b1, next, a1)] = looks.try_into().unwrap();
    assert!(b1 - a0 >= 5, "the 5 of this test");
    assert!((b0..=a0).contains(&u64::try_from(first.rejected).unwrap()));
    assert!((b1..=a1).contains(&u64::try_from(next.rejected).unwrap()));
    let said = text(&registry);
    let counted = said
        .lines()
        .find_map(|l| l.strip_prefix("bb_store_inserts_rejected_total "));
    let counted: u64 = counted.unwrap().parse().unwrap();
    assert!((b1 - a0..=a1 - b0).contains(&counted), "{counted}");
}
