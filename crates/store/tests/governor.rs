//! The governor: the rule as case tables without engines, and the signals read from a real ClickHouse and PostgreSQL
//! (docs/spec/flow.md#governor, docs/spec/flow.md#give-up-order).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::Store;
use bigbrotr_store::chain::Inputs;
use bigbrotr_store::disk::{self, DiskFreeMin, Guards};
use bigbrotr_store::governor::{
    self as gov, Bulk, ChainTimes, Disk, GiveWay, Governor, InMemory, Limits, Live, Signals, State,
    step,
};
use bigbrotr_store::metrics;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::{refetch, role_status};
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::transfer::{MonthCount, Received};
use bigbrotr_store::writer::Lane;
use prometheus_client::registry::Registry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

const GB: u64 = 1_000_000_000;
/// The cap of the worked example: 1 GB, so +5% is 50 MB and 1% is 10 MB.
const MAX: u64 = GB;
const MB: u64 = 1_000_000;

/// The thresholds of the table of docs/spec/flow.md#disk with `disk_free_min` = 180 GB: collection 240 GB, history
/// 300 GB, resume 12 GB above a guard.
const GUARDS: Guards = Guards {
    refuse: 180 * GB,
    collection: 240 * GB,
    history: 300 * GB,
    alert: 360 * GB,
    resume: 12 * GB,
};

fn sig(parts: u64, merge_pool: f64, chain_ratio: f64) -> Signals {
    Signals {
        parts,
        merge_pool,
        chain_ratio,
        delayed_inserts: 0,
        rejected_inserts: 0,
        disk_free: 1_000 * GB,
    }
}

/// A state of the rule.
fn state(credit: u64, bulk: Bulk) -> State {
    State {
        credit,
        bulk,
        ..State::START
    }
}

// Property: each branch of the rule gives the state the spec names for it: calm adds 5% of the cap (up to the cap)
// and lets bulk start, the dead band changes nothing, each hot signal alone halves, P > 600 stops history and bulk,
// a halving below 1% of the cap is 0 and pauses bulk. Source of truth: the sketch and the credit law of docs/spec/flow.md#governor; thresholds
// 150/300/600 parts, 0.9 merges from 150 parts, 0.25/0.5 chain, delayed > 0.
#[test]
fn decide() {
    let calm = sig(100, 0.5, 0.1);
    let at = |c| state(c, Bulk::MayStart);
    let with = |f: fn(&mut Signals)| {
        let mut s = calm;
        f(&mut s);
        s
    };
    let cases: Vec<(&str, Signals, State, State)> = vec![
        ("calm from 0", calm, State::START, at(50 * MB)),
        ("calm near the cap", calm, at(980 * MB), at(MAX)),
        ("calm at the cap", calm, at(MAX), at(MAX)),
        (
            "dead band by parts",
            with(|s| s.parts = 200),
            at(400 * MB),
            at(400 * MB),
        ),
        (
            "dead band at 150 parts",
            with(|s| s.parts = 150),
            at(400 * MB),
            at(400 * MB),
        ),
        (
            "a full merge pool with few parts is calm",
            with(|s| (s.parts, s.merge_pool) = (149, 1.0)),
            at(400 * MB),
            at(450 * MB),
        ),
        (
            "dead band by merges",
            with(|s| (s.parts, s.merge_pool) = (299, 0.9)),
            at(400 * MB),
            at(400 * MB),
        ),
        (
            "dead band by chain",
            with(|s| s.chain_ratio = 0.3),
            at(400 * MB),
            at(400 * MB),
        ),
        (
            "dead band keeps a pause",
            with(|s| s.parts = 300),
            State::START,
            state(0, Bulk::Pause),
        ),
        (
            "hot by parts",
            with(|s| s.parts = 301),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "hot by merges",
            with(|s| (s.parts, s.merge_pool) = (150, 0.91)),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "hot by chain",
            with(|s| s.chain_ratio = 0.51),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "hot by delayed inserts",
            with(|s| s.delayed_inserts = 1),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "rejected inserts alone",
            with(|s| s.rejected_inserts = 3),
            at(400 * MB),
            at(450 * MB),
        ),
        (
            "hot at the 1% floor",
            with(|s| s.parts = 400),
            at(20 * MB),
            at(10 * MB),
        ),
        (
            "hot below the 1% floor",
            with(|s| s.parts = 400),
            at(19 * MB),
            state(0, Bulk::Pause),
        ),
        (
            "P > 600",
            with(|s| s.parts = 601),
            at(MAX),
            state(0, Bulk::Pause),
        ),
        (
            "P = 600 is hot only",
            with(|s| s.parts = 600),
            at(MAX),
            at(500 * MB),
        ),
    ];
    for (name, s, now, want) in cases {
        assert_eq!(gov::decide(&s, &now, MAX, &GUARDS), want, "{name}");
    }
}

/// tick, P, M, L, credit after, bulk after, a word of the reason when the state changed.
type Tick = (u32, u64, f64, f64, u64, Bulk, Option<&'static str>);

// Property: the worked example gives, tick by tick, the credit and the import state of its table, and the
// log reasons of its lines.
// Source of truth: the table "Worked example" and its log lines in docs/spec/flow.md#give-up-order (cap 1 GB);
// the ranges of ticks 1-2, 4-8 and 12-14 are filled inside the ranges of the table.
#[test]
fn decide_worked_example() {
    let table: [Tick; 18] = [
        (0, 92, 0.41, 0.17, MAX, Bulk::MayStart, Some("+5%")),
        (1, 164, 0.66, 0.19, MAX, Bulk::MayStart, None),
        (2, 238, 0.84, 0.22, MAX, Bulk::MayStart, None),
        (
            3,
            312,
            0.93,
            0.26,
            500 * MB,
            Bulk::MayStart,
            Some("halve: parts 312 > 300, merges 0.93 > 0.9"),
        ),
        (4, 356, 0.95, 0.30, 250 * MB, Bulk::MayStart, Some("halve")),
        (5, 380, 0.96, 0.32, 125 * MB, Bulk::MayStart, Some("halve")),
        (
            6,
            410,
            0.97,
            0.33,
            62_500_000,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            7,
            430,
            0.97,
            0.35,
            31_250_000,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            8,
            452,
            0.98,
            0.36,
            15_625_000,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            9,
            461,
            0.98,
            0.37,
            0,
            Bulk::Pause,
            Some("halve below 1% of max"),
        ),
        (10, 433, 0.97, 0.31, 0, Bulk::Pause, None),
        (11, 362, 0.93, 0.22, 0, Bulk::Pause, None),
        (12, 288, 0.88, 0.12, 0, Bulk::Pause, None),
        (13, 220, 0.80, 0.10, 0, Bulk::Pause, None),
        (14, 163, 0.72, 0.09, 0, Bulk::Pause, None),
        (
            15,
            141,
            0.67,
            0.09,
            50 * MB,
            Bulk::MayStart,
            Some("+5% (calm: parts 141, merges 0.67, chain 0.09)"),
        ),
        (16, 128, 0.61, 0.14, 100 * MB, Bulk::MayStart, Some("+5%")),
        (17, 119, 0.58, 0.16, 150 * MB, Bulk::MayStart, Some("+5%")),
    ];
    // Before tick 0 the credit is at the cap and the import has not started.
    let mut now = state(MAX, Bulk::Pause);
    for (tick, p, m, l, credit, bulk, reason) in table {
        let s = step(&sig(p, m, l), &now, MAX, &GUARDS, false);
        assert_eq!(s.state, state(credit, bulk), "tick {tick}");
        match (reason, &s.reason) {
            (None, None) => {}
            (Some(want), Some(got)) => assert!(got.contains(want), "tick {tick}: {got}"),
            (want, got) => panic!("tick {tick}: reason {got:?}, want {want:?}"),
        }
        now = s.state;
    }
}

// Property: past the history guard live goes on for every relay, the credit is 0 and bulk `days` on a calm engine; at
// the collection guard live is `closed` and bulk `stop`; a guard holds until free space is above it by the resume
// margin, and is then left in the give-up order (collection, then history, then none). Source of truth: the rule and
// the live and bulk states of docs/spec/flow.md#governor, the threshold table and the resume margin of
// docs/spec/flow.md#disk (180 GB: guards at 300 and 240 GB, margin 12 GB).
#[test]
fn live_goes_on_until_the_collection_guard() {
    let free = |gb: u64| Signals {
        disk_free: gb * GB,
        ..sig(100, 0.5, 0.1)
    };
    let full = state(MAX, Bulk::MayStart);
    // (free GB, the guard before, the state after)
    let history = State {
        live: Live::Reading,
        disk: Disk::History,
        ..state(0, Bulk::Days)
    };
    let closed = State {
        live: Live::Closed,
        disk: Disk::Collection,
        ..state(0, Bulk::Stop)
    };
    let cases = [
        (299, full, history),
        (300, full, full),
        (311, history, history),
        (312, history, state(50 * MB, Bulk::MayStart)),
        (239, history, closed),
        (239, full, closed),
        (251, closed, closed),
        (252, closed, history),
        (400, closed, state(50 * MB, Bulk::MayStart)),
    ];
    for (gb, now, want) in cases {
        assert_eq!(
            gov::decide(&free(gb), &now, MAX, &GUARDS),
            want,
            "{gb} GB free after {now:?}"
        );
    }
    // The guard comes first: 1,000 parts and a calm engine give the same disk states.
    let flood = Signals {
        parts: 1_000,
        ..free(239)
    };
    assert_eq!(gov::decide(&flood, &full, MAX, &GUARDS), closed);
    let reason = step(&free(299), &full, MAX, &GUARDS, false).reason.unwrap();
    assert!(reason.contains("history guard"), "{reason}");
    let reason = step(&free(239), &history, MAX, &GUARDS, false)
        .reason
        .unwrap();
    assert!(reason.contains("collection guard"), "{reason}");
}

/// The chain time of a calm epoch: 0.1 of the 10 s epoch of the bulk lane.
const CALM_CHAIN: Duration = Duration::from_secs(1);

/// The side of the bulk lane: the chain times and the chain in flight; and the summary that collect gives the governor.
struct Writer {
    ended: watch::Sender<ChainTimes>,
    running: watch::Sender<Option<SystemTime>>,
    collect: watch::Sender<serde_json::Value>,
}

/// A governor on its own pools, with guards that a test disk never reaches, and its writer.
fn new_governor(pool: &Pool, m: metrics::StoreMetrics) -> (Governor, Writer) {
    transfer_governor(pool, 0, Received::default(), m)
}

/// `new_governor` with `transfer_per_month` and the counters of the sockets.
fn transfer_governor(
    pool: &Pool,
    transfer_per_month: u64,
    received: Received,
    m: metrics::StoreMetrics,
) -> (Governor, Writer) {
    let limits = Limits {
        disk_free_min: DiskFreeMin::Bytes(0),
        transfer_per_month,
    };
    governor_of(pool, limits, received, m)
}

/// A governor of `limits` on its own pools, and its writer.
fn governor_of(
    pool: &Pool,
    limits: Limits,
    received: Received,
    m: metrics::StoreMetrics,
) -> (Governor, Writer) {
    let (ended, ended_rx) = watch::channel(ChainTimes::default());
    let (running, running_rx) = watch::channel(None);
    let (collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let g = Governor::new(
        pool.credit(),
        limits,
        received,
        ended_rx,
        running_rx,
        collect_rx,
        m,
    );
    let w = Writer {
        ended,
        running,
        collect,
    };
    (g, w)
}

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

/// Ticks from `t` on until the credit is above 0; the next tick time. No chain is in flight, so L is 0 unless the
/// caller sent chain times. The delayed inserts are those of the whole engine, which every test shares: they can make
/// a tick hot, so the credit rises within a few ticks.
async fn raise_credit(g: &mut Governor, pool: &Pool, db: &TempDb, mut t: u64) -> u64 {
    let end = t + 20 * 10;
    while pool.credit().get() == 0 && t < end {
        run(g, db, &[t]).await;
        t += 10;
    }
    assert!(
        pool.credit().get() > 0,
        "no calm tick in 20: the engine is busy"
    );
    t
}

/// One tick of the governor at `at` s, and the state that it gives collect.
async fn tick(g: &mut Governor, db: &TempDb, at: u64) -> State {
    g.tick(db.store(), time(at)).await.unwrap()
}

/// Runs the governor on an injected clock of the ticks `at`, then the clock ends.
async fn run(g: &mut Governor, db: &TempDb, at: &[u64]) {
    let (tx, rx) = mpsc::channel(at.len());
    for s in at {
        tx.send(time(*s)).await.unwrap();
    }
    drop(tx);
    gov::run(db.store(), g, rx).await;
}

// Property: with merges stopped, 320 one-row insert blocks into one partition give P = 320 in the governor row and in
// `bb_store_parts_max{table}`; the next tick halves the credit, sets it on the history pool and the row names the
// reason.
// Source of truth: the number of insert blocks (one part each while merges stop), the credit law of
// docs/spec/flow.md#governor, and for the free bytes of the row the disk `default` in
// system.disks (`TempDb::between_free_reads`).
#[tokio::test]
async fn signals_from_engine() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query("CREATE TABLE flood (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple()")
        .execute()
        .await
        .unwrap();
    ch.query("SYSTEM STOP MERGES flood")
        .execute()
        .await
        .unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let mut registry = Registry::default();
    let (mut g, w) = new_governor(&pool, metrics::register(&mut registry));
    let t = raise_credit(&mut g, &pool, &db, 1_000).await;
    let before = pool.credit().get();

    // 320 one-row insert blocks in one statement: each block is a part, as 320 statements would give, in 0.1 s
    // instead of 20 s.
    ch.query(
        "INSERT INTO flood SELECT number FROM numbers(320) SETTINGS max_block_size = 1, \
         max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0",
    )
    .execute()
    .await
    .unwrap();
    // The median of L needs six.
    for _ in 0..6 {
        w.ended.send_modify(|t| t.push(CALM_CHAIN));
    }
    run(&mut g, &db, &[t]).await;

    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.at, time(t));
    assert_eq!(r.l, Some(0.1));
    assert_eq!(r.credit, i64::try_from(before / 2).unwrap());
    assert_eq!((r.cap, r.p), (i64::try_from(MAX).unwrap(), Some(320.0)));
    assert_eq!(
        (r.live, r.bulk, r.guard),
        (Live::Reading, Bulk::MayStart, Disk::None)
    );
    assert!(
        r.reason.contains("halve") && r.reason.contains("parts 320 > 300"),
        "{}",
        r.reason
    );

    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    assert!(
        text.contains("bb_store_parts_max{table=\"flood\"} 320\n"),
        "{text}"
    );
    for name in [
        "bb_store_governor_credit_ratio",
        "bb_store_parts_max",
        "bb_store_merge_pool_ratio",
        "bb_store_inserts_delayed_total",
        "bb_store_inserts_rejected_total",
        "bb_store_wanted_ids",
        "bb_store_disk_free_ratio",
        "bb_store_disk_free_min_bytes",
    ] {
        // A counter has its HELP line on the family name, without `_total`.
        let family = name.trim_end_matches("_total");
        assert!(
            text.contains(&format!("# HELP {family} ")),
            "{name}: {text}"
        );
        assert!(
            text.lines()
                .any(|l| l.starts_with(&format!("{name} ")) || l.starts_with(&format!("{name}{{"))),
            "{name}: {text}"
        );
    }

    db.between_free_reads(async || {
        tick(&mut g, &db, t).await;
        let r = row::read(db.postgres()).await.unwrap().unwrap();
        (u64::try_from(r.disk_free).unwrap(), ())
    })
    .await;
}

// Property: a tick that cannot read ClickHouse halves the credit (no signal is no proof of calm), still writes the
// row with P, M and L unknown, and names the reason; `/readyz` of collect gives that reason too (docs/spec/deploy.md#ready),
// where the ticks before say that both engines answer.
// Source of truth: the transient engine error row of docs/spec/code.md (the governor lowers the credit); the
// ClickHouse database is dropped for real, so every read of the governor fails.
#[tokio::test]
async fn engine_unreadable_halves() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let metrics = metrics::StoreMetrics::default();
    let (mut g, _w) = new_governor(&pool, metrics.clone());
    let t = raise_credit(&mut g, &pool, &db, 2_000).await;
    assert_eq!(metrics.engines.answer(), Ok(()));
    let before = pool.credit().get();
    let known = row::read(db.postgres()).await.unwrap().unwrap();

    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    run(&mut g, &db, &[t]).await;

    assert_eq!(pool.credit().get(), before / 2);
    let why = metrics.engines.answer().unwrap_err();
    assert!(why.starts_with("ClickHouse refused a statement: "), "{why}");
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, r.p, r.m, r.l), (time(t), None, None, None));
    assert_eq!(r.disk_free, known.disk_free, "the last read, not 0");
    assert!(r.reason.contains("engine read failed"), "{}", r.reason);
}

// Property: a tick whose row PostgreSQL refuses makes collect not ready at once, with that reason, though both engines gave
// their signals; the next row that it takes makes it ready again. Source of truth: docs/spec/deploy.md#ready; a table that
// this test takes away and gives back.
#[tokio::test]
async fn a_refused_row_is_not_ready() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let metrics = metrics::StoreMetrics::default();
    let (mut g, _w) = new_governor(&pool, metrics.clone());
    let t = raise_credit(&mut g, &pool, &db, 2_000).await;
    assert_eq!(metrics.engines.answer(), Ok(()));
    let sql = async |sql: &str| db.postgres().batch_execute(sql).await.unwrap();
    sql("ALTER TABLE governor RENAME TO away").await;
    assert!(g.tick(db.store(), time(t)).await.is_err());
    let why = metrics.engines.answer().unwrap_err();
    assert!(why.starts_with("PostgreSQL "), "{why}");
    sql("ALTER TABLE away RENAME TO governor").await;
    g.tick(db.store(), time(t + 10)).await.unwrap();
    assert_eq!(metrics.engines.answer(), Ok(()));
}

// Property: a ClickHouse that takes each request and never answers holds no tick: the row, the heartbeat of collect, is
// written with its time and no signal, as for one that refuses. Source of truth: docs/spec/flow.md#governor; a proxy of
// this test that passes the requests until it is told to hold them; the row by SQL.
#[tokio::test]
async fn a_held_engine_holds_no_tick() {
    let db = TempDb::new().await;
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (user, address) = ch.trim_end_matches('/').rsplit_once('@').unwrap();
    let (port, hold) = held_proxy(address.to_owned()).await;
    let url = format!("{user}@127.0.0.1:{port}/{}", db.name());
    let store = Store::connect(&url, &db.postgres_url()).await.unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, _w) = new_governor(&pool, metrics::StoreMetrics::default());
    g.tick(&store, time(5_000)).await.unwrap();
    hold.send_replace(true);
    let tick = g.tick(&store, time(5_010));
    tokio::time::timeout(Duration::from_secs(60), tick)
        .await
        .expect("ClickHouse holds the tick")
        .unwrap();
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, r.p), (time(5_010), None));
    assert!(r.reason.contains("engine read failed"), "{}", r.reason);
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

// Property: a governor whose first tick cannot read ClickHouse keeps the credit at 0 and writes no row, so no reader
// takes an unread disk as a fact.
// Source of truth: docs/spec/flow.md#governor (no signal is no proof of calm; an absent row is no go-ahead); the
// ClickHouse database is dropped for real before the first tick.
#[tokio::test]
async fn first_tick_unreadable_writes_no_row() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, _w) = new_governor(&pool, metrics::StoreMetrics::default());
    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    let state = g.tick(db.store(), time(3_000)).await.unwrap();
    assert_eq!(state, State::START);
    assert_eq!(pool.credit().get(), 0);
    assert_eq!(row::read(db.postgres()).await.unwrap(), None);
}

// Property: `wanted` of the row and `bb_store_wanted_ids` are the ids in the memory of collect with the rows of
// `refetch`, and `stages.store.wanted_max` what that memory holds with the same rows. A full memory is no signal: the
// credit goes up on a calm engine as before. A job that ticks while collect is stopped counts the rows of `refetch`
// alone and keeps the last most. Source of truth: the rows and the numbers of this test, and docs/spec/flow.md#governor.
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
    let read = async || {
        let r = row::read(pg).await.unwrap().unwrap();
        (r.wanted, r.stages["store"]["wanted_max"].as_u64())
    };
    let memory = Arc::new(std::sync::Mutex::new(InMemory::default()));
    let pool = Pool::new(MB, MAX, MB);
    let mut registry = Registry::default();
    let (g, _w) = new_governor(&pool, metrics::register(&mut registry));
    let says = Arc::clone(&memory);
    let mut g = g.with_wanted(move || *says.lock().unwrap());
    let t = raise_credit(&mut g, &pool, &db, 1_000).await;
    assert_eq!(read().await, (3, Some(3)));

    let full = InMemory {
        ids: 9_000,
        most: 9_000,
    };
    *memory.lock().unwrap() = full;
    let before = pool.credit().get();
    let state = tick(&mut g, &db, t).await;
    assert!(state.credit >= before, "{state:?}");
    assert_eq!(read().await, (9_003, Some(9_003)));
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    assert!(text.contains("bb_store_wanted_ids 9003\n"), "{text}");
    drop(g);

    gov::go_ahead(db.store(), FREE).await;
    assert_eq!(read().await, (3, Some(9_003)));
}

// Property: one slow chain among quick ones holds nothing: the credit does not fall and bulk work goes on, also when it
// took 3 epochs; six slow chains halve the credit, and so does one chain in flight that is older than its epoch, by
// more at each tick while it stays stuck; a chain in flight at a third of its epoch holds nothing. The first chain of a
// start, slow or not, is no signal.
// Source of truth: docs/spec/flow.md#governor (L, the hot threshold 0.5, the credit law) and the disk stall of
// docs/spec/flow.md#epoch, in which no part is written and no insert is delayed; the `governor` row read by SQL.
#[tokio::test]
async fn one_slow_chain_holds_nothing() {
    async fn l_and_reason(db: &TempDb) -> (f32, String) {
        let r = row::read(db.postgres()).await.unwrap().unwrap();
        (r.l.unwrap(), r.reason)
    }
    let slow = Duration::from_secs(30);
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, w) = new_governor(&pool, metrics::StoreMetrics::default());

    w.ended.send_modify(|t| t.push(slow));
    run(&mut g, &db, &[4_000]).await;
    assert_eq!(l_and_reason(&db).await.0, 0.0, "one chain is no median");
    let mut t = raise_credit(&mut g, &pool, &db, 4_010).await;

    // One slow chain, then two more with quick ones around them: L stays that of a quick chain.
    for chains in [
        vec![CALM_CHAIN, CALM_CHAIN, CALM_CHAIN, CALM_CHAIN, slow],
        vec![CALM_CHAIN, slow, CALM_CHAIN, CALM_CHAIN, slow],
    ] {
        let before = pool.credit().get();
        for c in chains {
            w.ended.send_modify(|t| t.push(c));
        }
        run(&mut g, &db, &[t]).await;
        t += 10;
        let (l, reason) = l_and_reason(&db).await;
        assert_eq!(l, 0.1, "{reason}");
        assert!(!reason.contains("halve"), "{reason}");
        assert!(pool.credit().get() >= before, "{reason}");
    }

    // A chain in flight at a third of its epoch.
    w.running
        .send_replace(Some(time(t) - Duration::from_secs(3)));
    run(&mut g, &db, &[t]).await;
    assert_eq!(l_and_reason(&db).await.0, 0.15);
    // The same one, stuck: 13 s, then 23 s of a 10 s epoch, half of each.
    for (at, l) in [(t + 10, 0.65), (t + 20, 1.15)] {
        let before = pool.credit().get();
        run(&mut g, &db, &[at]).await;
        let (got, reason) = l_and_reason(&db).await;
        assert_eq!(got, l, "{reason}");
        assert_eq!(pool.credit().get(), before / 2, "{reason}");
        assert!(reason.contains(&format!("chain {l:.2} > 0.5")), "{reason}");
    }
    w.running.send_replace(None);

    // Quick chains again, then six slow ones.
    for _ in 0..6 {
        w.ended.send_modify(|t| t.push(CALM_CHAIN));
    }
    t = raise_credit(&mut g, &pool, &db, t + 30).await;
    let before = pool.credit().get();
    for _ in 0..6 {
        w.ended.send_modify(|t| t.push(slow));
    }
    run(&mut g, &db, &[t]).await;
    let (l, reason) = l_and_reason(&db).await;
    assert_eq!(l, 3.0, "{reason}");
    assert_eq!(pool.credit().get(), before / 2, "{reason}");
}

// Property: the row says what lowered the credit last, until it is at its cap again: the start, whose credit is 0; a hot
// signal, over the start, and the rise after it does not take the word away; the quota of the day and a guard of the disk,
// whatever the engine says. At the cap there is no word, and none in the row of a job, which has no credit. Source of
// truth: docs/spec/flow.md#credit-cut; the `governor` row.
#[tokio::test]
async fn the_row_says_what_cut_the_credit() {
    async fn cut(db: &TempDb) -> serde_json::Value {
        let r = row::read(db.postgres()).await.unwrap().unwrap();
        r.stages["store"]["credit_cut"].clone()
    }
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let none = metrics::StoreMetrics::default;
    let (mut g, w) = new_governor(&pool, none());
    // The first tick has no count of the delayed inserts of the engine that every test shares, so no other test makes it
    // hot.
    run(&mut g, &db, &[4_000]).await;
    assert_eq!(
        (pool.credit().get(), cut(&db).await),
        (50 * MB, "start".into())
    );
    for _ in 0..6 {
        w.ended.send_modify(|t| t.push(Duration::from_secs(30)));
    }
    run(&mut g, &db, &[4_010]).await;
    assert_eq!(
        (pool.credit().get(), cut(&db).await),
        (25 * MB, "database".into())
    );
    for _ in 0..6 {
        w.ended.send_modify(|t| t.push(CALM_CHAIN));
    }
    let mut t = 4_020;
    while pool.credit().get() < MAX {
        assert!(t < 7_000, "the engine is busy: no 20 calm ticks");
        assert_eq!(cut(&db).await, "database");
        run(&mut g, &db, &[t]).await;
        t += 10;
    }
    assert_eq!(cut(&db).await, serde_json::Value::Null);

    let received = Received::default();
    let (mut g, _w) = transfer_governor(&pool, 1_919_191_919, received.clone(), none());
    received.history(100 * MB);
    run(&mut g, &db, &[DEC_13_NOON]).await;
    assert_eq!(
        (pool.credit().get(), cut(&db).await),
        (0, "transfer".into())
    );

    for (disk_free_min, ..) in under_guards(free_space(&db).await) {
        let limits = Limits {
            disk_free_min,
            transfer_per_month: 0,
        };
        let (mut g, _w) = governor_of(&pool, limits, Received::default(), none());
        run(&mut g, &db, &[4_000]).await;
        assert_eq!((pool.credit().get(), cut(&db).await), (0, "disk".into()));
    }

    let no_pool = Pool::new(0, 0, 0);
    let (mut g, _w) = new_governor(&no_pool, none());
    run(&mut g, &db, &[4_000]).await;
    assert_eq!(cut(&db).await, serde_json::Value::Null);
}

/// A governor of `pool` on the writer of the bulk lane of `db`, whose chain has the clock `clock`; and that writer.
async fn fed_governor(
    db: &TempDb,
    pool: &Pool,
    clock: &Manual,
) -> (Governor, bigbrotr_store::writer::Writer) {
    let writer = db.writers().await.bulk.with_inputs(Inputs {
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    let limits = Limits {
        disk_free_min: DiskFreeMin::Bytes(0),
        transfer_per_month: 0,
    };
    let g = Governor::new(
        pool.credit(),
        limits,
        Received::default(),
        writer.chain_times(),
        writer.chain_running(),
        watch::channel(serde_json::Value::Null).1,
        metrics::StoreMetrics::default(),
    );
    (g, writer)
}

// Property: a tick that comes late misses no chain: 8 epochs of a real chain end with no tick among them, and the next
// tick reads L from the median of the last 6, so it is no calm one by default; a tick after which no chain ended, with
// none in flight, reads 0. Source of truth: `chain_ms` of the `batch` rows, read by SQL, and docs/spec/flow.md#governor
// (L: the nearest rank, by hand the third of 6, over the epoch of 10 s).
#[tokio::test]
async fn late_tick_reads_every_chain() {
    /// 2026-12-10 00:00:00 UTC.
    const START_MS: i64 = 1_796_860_800_000;
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let clock = Manual::new(START_MS);
    let (mut g, writer) = fed_governor(&db, &pool, &clock).await;
    let (tx, rx) = mpsc::channel(1);
    let (acks_tx, mut acks) = watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, writer, acks_tx));
    let mut deadline = clock.deadline();
    let mut due = START_MS;
    for _ in 0..8 {
        let next = deadline.wait_for(|d| d.is_some_and(|d| d > due)).await;
        due = next.unwrap().unwrap();
        clock.set(due);
        let number = u64::try_from(due).unwrap();
        acks.wait_for(|a| a.as_ref().is_some_and(|a| a.epoch >= number))
            .await
            .unwrap();
    }

    let at = u64::try_from(due / 1_000).unwrap();
    tick(&mut g, &db, at).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    let last = "SELECT chain_ms FROM batch ORDER BY epoch DESC LIMIT 6";
    let last = db.postgres().query(last, &[]).await.unwrap();
    let mut last: Vec<i32> = last.iter().map(|r| r.get(0)).collect();
    last.sort_unstable();
    let want = f64::from(last[2]) / 10_000.0;
    let got = f64::from(r.l.unwrap());
    assert!((got - want).abs() < 1e-6, "L {got}, want {want}: {last:?}");

    tick(&mut g, &db, at + 10).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, r.l), (time(at + 10), Some(0.0)));
    drop(tx);
    chain.await.unwrap().unwrap();
}

// Property: in a disk stall the chain of a real writer feeds the governor its age: while a second session holds
// `batch`, the epoch transaction waits, `Writer::chain_running` keeps the time of the take, and with the clock 15 s
// past it a tick reads L = 0.75, half that age over the 10 s epoch, and halves the credit; after the hold ends the
// value goes at the acknowledgement. Source of truth: the clock the test sets, the lock wait in `pg_locks`, the
// `governor` row read by SQL, and docs/spec/flow.md#governor ("only the age of the stuck chain shows it, at the first
// tick at which the chain is older than an epoch"; the hot threshold 0.5 and the credit law).
#[tokio::test]
async fn held_epoch_halves_credit() {
    /// 2026-12-10 00:00:00 UTC.
    const START_MS: i64 = 1_796_860_800_000;
    let ms_time = |ms: i64| UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap());
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let clock = Manual::new(START_MS);
    let (mut g, writer) = fed_governor(&db, &pool, &clock).await;
    let running = writer.chain_running();
    // The ticks that raise the credit come before the clock of the chain, and no epoch is in flight in them.
    raise_credit(
        &mut g,
        &pool,
        &db,
        u64::try_from(START_MS / 1_000).unwrap() - 400,
    )
    .await;
    let before = pool.credit().get();

    let (tx, rx) = mpsc::channel(1);
    let (acks_tx, mut acks) = watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, writer, acks_tx));
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    let due = clock
        .deadline()
        .wait_for(Option::is_some)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(due, START_MS + 10_000);
    clock.set(due);
    let waiting =
        "SELECT count(*) FROM pg_locks WHERE relation = 'batch'::regclass AND NOT granted";
    tokio::time::timeout(Duration::from_secs(600), async {
        while db
            .postgres()
            .query_one(waiting, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {}
    })
    .await
    .unwrap_or_else(|_| panic!("no epoch transaction waits for batch in 600 s"));
    assert_eq!(*running.borrow(), Some(ms_time(due)));

    let stalled = due + 15_000;
    clock.set(stalled);
    g.tick(db.store(), ms_time(stalled)).await.unwrap();
    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.l, Some(0.75), "half of 15 s in flight / the 10 s epoch");
    assert_eq!(r.credit, i64::try_from(before / 2).unwrap());
    assert!(r.reason.contains("chain 0.75 > 0.5"), "{}", r.reason);
    assert_eq!(*running.borrow(), Some(ms_time(due)));

    db.postgres().batch_execute("COMMIT").await.unwrap();
    let ack = acks.wait_for(Option::is_some).await.unwrap().unwrap();
    // The chain was longer than its epoch, so the next epoch is due at the acknowledgement.
    let next = *running.borrow();
    assert_ne!(next, Some(ms_time(due)), "at the ack of {}", ack.epoch);
    drop(tx);
    chain.await.unwrap().unwrap();
}

// Property: a governor that no writer feeds (both chain senders dropped, as for the tick of a job while collect is
// stopped) reads L = 0, so its calm ticks raise the credit and give bulk work `may_start`.
// Source of truth: the collect-stopped exception of docs/spec/flow.md#governor (the job goes ahead by the result of
// its own tick) and the failing sequence of PR #1103's second review (6 ticks of `pause`, L = 5.0).
#[tokio::test]
async fn unfed_governor_lets_bulk_start() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, w) = new_governor(&pool, metrics::StoreMetrics::default());
    drop(w);
    let t = raise_credit(&mut g, &pool, &db, 6_000).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(
        (r.at, r.l, r.bulk),
        (time(t - 10), Some(0.0), Bulk::MayStart)
    );
}

// Property: bulk work gets `may_start` only from a calm tick. P > 600, a hot tick that takes the
// credit below 1% of the cap and the history guard give `pause`; a hot tick that leaves credit keeps the go-ahead (the
// import of the worked example runs through ticks 3 to 8); the collection guard gives `stop`, which holds only while
// that guard holds: after it a dead band gives `pause`, not `stop` and not `may_start`.
// Source of truth: the `bulk` paragraph and the rule of docs/spec/flow.md#governor, step 3 and the worked example of
// docs/spec/flow.md#give-up-order; the guards of docs/spec/flow.md#disk at 180 GB (collection 240, history 300 GB).
#[test]
fn bulk_go_ahead() {
    let on = |s: Signals, gb: u64| Signals {
        disk_free: gb * GB,
        ..s
    };
    let calm = sig(100, 0.5, 0.1);
    let dead = sig(200, 0.5, 0.1);
    let going = state(400 * MB, Bulk::MayStart);
    // (name, signals, state before, bulk after)
    let cases = [
        ("P > 600", sig(601, 0.5, 0.1), going, Bulk::Pause),
        (
            "hot below 1%",
            sig(400, 0.5, 0.1),
            state(19 * MB, Bulk::MayStart),
            Bulk::Pause,
        ),
        (
            "hot with credit left",
            sig(400, 0.5, 0.1),
            going,
            Bulk::MayStart,
        ),
        ("history guard", on(calm, 299), going, Bulk::Days),
        ("history guard, dead band", on(dead, 299), going, Bulk::Days),
        (
            "history guard, dead band keeps the days",
            on(dead, 299),
            state(0, Bulk::Days),
            Bulk::Days,
        ),
        (
            "history guard, dead band keeps a pause",
            on(dead, 299),
            state(0, Bulk::Pause),
            Bulk::Pause,
        ),
        (
            "history guard, hot",
            on(sig(301, 0.5, 0.1), 299),
            state(0, Bulk::Days),
            Bulk::Pause,
        ),
        (
            "history guard, P > 600",
            on(sig(601, 0.5, 0.1), 299),
            going,
            Bulk::Pause,
        ),
        (
            "history guard, calm again",
            on(calm, 299),
            state(0, Bulk::Pause),
            Bulk::Days,
        ),
        (
            "above the guard, the dead band lets nothing more start",
            dead,
            state(0, Bulk::Days),
            Bulk::Days,
        ),
        (
            "above the guard, calm",
            calm,
            state(0, Bulk::Days),
            Bulk::MayStart,
        ),
        ("collection guard", on(calm, 239), going, Bulk::Stop),
        (
            "dead band keeps a pause",
            dead,
            state(0, Bulk::Pause),
            Bulk::Pause,
        ),
        ("calm", calm, state(0, Bulk::Pause), Bulk::MayStart),
    ];
    for (name, s, now, want) in cases {
        assert_eq!(gov::decide(&s, &now, MAX, &GUARDS).bulk, want, "{name}");
    }
    // A change under the guard says which jobs it holds; no change says nothing.
    let held = State {
        live: Live::Reading,
        disk: Disk::History,
        ..state(0, Bulk::Days)
    };
    let hot = on(sig(301, 0.5, 0.1), 299);
    let said = step(&hot, &held, MAX, &GUARDS, false);
    assert_eq!(
        said.reason.as_deref(),
        Some("no job may start: parts 301 > 300")
    );
    let said = step(&on(calm, 299), &said.state, MAX, &GUARDS, false);
    assert_eq!(
        (said.state, said.reason.as_deref()),
        (held, Some("only the daily statistics may start"))
    );
    let said = step(&on(calm, 299), &held, MAX, &GUARDS, false);
    assert_eq!(said.reason, None);
    // After the collection guard, 400 GB free: a dead band, then a calm tick.
    let closed = gov::decide(&on(calm, 239), &state(0, Bulk::Pause), MAX, &GUARDS);
    assert_eq!((closed.bulk, closed.disk), (Bulk::Stop, Disk::Collection));
    let mut now = closed;
    for (s, want) in [(dead, Bulk::Pause), (calm, Bulk::MayStart)] {
        now = gov::decide(&on(s, 400), &now, MAX, &GUARDS);
        assert_eq!(now.bulk, want, "{now:?}");
    }
}

// Property: a live over its target of 5 s stops no job up to 15 s, three times the target; past them the jobs wait until
// it is back at the target, and one whose lag nobody knows holds them no longer. A live that is late for good holds them
// for 10 min, then lets them go for 5 min, again and again; and whatever live does, also when it is in time for one tick
// now and then, the jobs have a third of the time less one wait. Source of truth: docs/spec/flow.md#jobs-wait, the ticks
// counted here by hand.
#[test]
fn the_wait_for_live_has_a_bound() {
    const FALLS: [f64; 7] = [2.0, 10.0, 16.0, 14.0, 5.1, 5.0, 14.0];
    let of = |lag_s: &dyn Fn(u64) -> Option<f64>| -> Vec<bool> {
        let mut way = GiveWay::default();
        let ticks = 0..6 * 60 * 6_u64;
        ticks.map(|n| way.tick(time(n * 10), lag_s(n))).collect()
    };
    let waits = |late: &dyn Fn(u64) -> bool| of(&|n| Some(if late(n) { 15.1 } else { 5.0 }));
    let lengths = |waits: &[bool]| -> Vec<(bool, usize)> {
        let same = waits.chunk_by(|a, b| a == b);
        same.map(|c| (c[0], c.len())).take(4).collect()
    };
    assert_eq!(lengths(&waits(&|_| false)), [(false, 2_160)]);
    assert_eq!(lengths(&of(&|_| Some(15.0))), [(false, 2_160)]);
    let falls = |n: u64| FALLS.get(usize::try_from(n).unwrap()).copied();
    assert_eq!(
        lengths(&of(&|n| falls(n).or(Some(10.0)))),
        [(false, 2), (true, 3), (false, 2_155)]
    );
    let ends = |n: u64| (n < 4).then_some(16.0);
    assert_eq!(lengths(&of(&ends)), [(true, 4), (false, 2_156)]);
    assert_eq!(
        lengths(&waits(&|n| (6..9).contains(&n))),
        [(false, 6), (true, 3), (false, 2_151)]
    );
    assert_eq!(
        lengths(&waits(&|_| true)),
        [(true, 60), (false, 30), (true, 60), (false, 30)]
    );
    for every in [1, 2, 3, 7, 59, 60, 61, 400] {
        for in_time in [1, 5, 30] {
            let all = waits(&|n| n % (every + in_time) >= in_time);
            let go = all.iter().filter(|waits| !*waits).count();
            assert!((all.len() - go) <= 60 + 2 * go, "{every} {in_time}: {go}");
        }
    }
    // The clock of the host goes 8 h ahead in a wait: the jobs go on for their 5 min, not for 4 h.
    let mut way = GiveWay::default();
    let ahead = |n: u64| if n < 30 { 0 } else { 8 * 3_600 };
    let waits: Vec<bool> = (0..200)
        .map(|n| way.tick(time(n * 10 + ahead(n)), Some(15.1)))
        .collect();
    assert_eq!(
        lengths(&waits),
        [(true, 30), (false, 30), (true, 60), (false, 30)]
    );
}

// Property: a live lag past three times its target takes the go-ahead from every job, in the row that they ask, and says
// so, until live is back at the target; below that, and then, the jobs have it, for the rule of the engine went on beside
// the wait: its word is what a job gets that gives live no way. With no collect there is no live to wait for, whatever
// its last row says. Source of truth: docs/spec/flow.md#jobs-wait, the target of the live lag of
// docs/spec/flow.md#alerts (`LiveLagHigh`: 5 s), the `collect` part sent here.
#[tokio::test]
async fn a_late_live_takes_the_go_ahead() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, w) = new_governor(&pool, metrics::StoreMetrics::default());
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
        w.collect.send_replace(part);
        // The engine is shared: a busy moment makes a tick that is not calm.
        let mut tries = 0..CALM_TRIES;
        while g.tick(db.store(), SystemTime::now()).await.unwrap().bulk != Bulk::MayStart {
            tries.next().expect("no calm tick: the engine is busy");
        }
        let row = row::read(db.postgres()).await.unwrap().unwrap();
        let want = if waits { Bulk::Pause } else { Bulk::MayStart };
        assert_eq!(row.bulk, want, "{lag_s:?}");
        assert_eq!(gov::go_ahead(db.store(), FREE).await, want, "{lag_s:?}");
        let beside = gov::go_ahead_beside_live(db.store(), FREE).await;
        assert_eq!(beside, Bulk::MayStart, "{lag_s:?}");
        assert_eq!(gov::gives_way(db.store()).await, waits, "{lag_s:?}");
    }
    let late = serde_json::json!({ "at_ms": 7, "lag": { "live_p95_s": 16.0 } });
    w.collect.send_replace(late);
    g.tick(db.store(), SystemTime::now()).await.unwrap();
    assert!(gov::gives_way(db.store()).await);
    drop(collect);
    while db.store().collect_locked().await.unwrap() {}
    assert!(!gov::gives_way(db.store()).await);
}

/// A row of the governor written at `at` with `bulk`.
fn row_at(at: SystemTime, bulk: Bulk) -> row::Governor {
    row::Governor {
        at,
        credit: 0,
        cap: 1,
        live: Live::Reading,
        bulk,
        guard: Disk::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 0,
        wanted: 0,
        reason: "test".to_owned(),
        stages: serde_json::json!({}),
    }
}

// Property: while a session holds the collect lock, `go_ahead` gives the `bulk` of a fresh row; no row, a row more
// than 30 s older and a row more than 30 s ahead of the clock are no go-ahead (`pause`); 30 s exactly, on either side,
// is still fresh. The edge is decided on the row as read back from PostgreSQL and a clock the test holds
// (`go_ahead_at`); `go_ahead` itself reads the host clock, so its cases stand 1 h from the edge, and its fresh case is
// asserted only when the test's own clock shows that no more than 30 s passed (a slow host cannot make a wrong answer
// pass or a right one fail).
// Source of truth: "treat a row older than 30 s as no go-ahead" of docs/spec/flow.md#governor; the times are written
// into the row, nothing waits.
#[tokio::test]
async fn go_ahead_needs_a_fresh_row() {
    let db = TempDb::new().await;
    let _collect = db.store().collect_lock().await.unwrap();
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause, "no row");
    assert_eq!(gov::go_ahead_at(None, SystemTime::now()), Bulk::Pause);
    let s = Duration::from_secs;
    let ms = Duration::from_millis;
    // A whole second: PostgreSQL keeps microseconds, so the row read back holds this time exactly.
    let at = UNIX_EPOCH + s(1_797_584_230);
    let cases = [
        (at + s(30), Bulk::MayStart, Bulk::MayStart),
        (at + s(30) + ms(1), Bulk::MayStart, Bulk::Pause),
        (at - s(30), Bulk::MayStart, Bulk::MayStart),
        (at - s(30) - ms(1), Bulk::MayStart, Bulk::Pause),
        (at + s(5), Bulk::MayStart, Bulk::MayStart),
        (at + s(5), Bulk::Stop, Bulk::Stop),
        (at + s(5), Bulk::Pause, Bulk::Pause),
    ];
    for (now, bulk, want) in cases {
        row::upsert(db.postgres(), &row_at(at, bulk)).await.unwrap();
        let read = row::read(db.postgres()).await.unwrap();
        assert_eq!(read.as_ref().map(|r| r.at), Some(at));
        assert_eq!(
            gov::go_ahead_at(read.as_ref(), now),
            want,
            "{bulk:?} at {now:?}"
        );
    }
    let hour = s(3_600);
    for at in [SystemTime::now() - hour, SystemTime::now() + hour] {
        row::upsert(db.postgres(), &row_at(at, Bulk::MayStart))
            .await
            .unwrap();
        assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause, "{at:?}");
    }
    let at = SystemTime::now();
    row::upsert(db.postgres(), &row_at(at, Bulk::Stop))
        .await
        .unwrap();
    let got = gov::go_ahead(db.store(), FREE).await;
    if SystemTime::now().duration_since(at).unwrap_or_default() <= s(30) {
        assert_eq!(got, Bulk::Stop);
    }
}
/// A `disk_free_min` of 0: no free space is under a guard.
const FREE: DiskFreeMin = DiskFreeMin::Bytes(0);

/// The ticks that a test of the go-ahead tries before it takes the engine as busy.
const CALM_TRIES: usize = 20;

/// `go_ahead` with no session on the collect lock, again until it gives `may_start`: a delayed insert of another test
/// on the engine makes a tick hot, so a calm tick comes within a few.
async fn alone_may_start(db: &TempDb, min: DiskFreeMin) {
    for _ in 0..CALM_TRIES {
        if gov::go_ahead(db.store(), min).await == Bulk::MayStart {
            return;
        }
    }
    panic!("no calm tick in {CALM_TRIES}: the engine is busy");
}

/// The free space of the disk of the storage policies now, as the governor reads it.
async fn free_space(db: &TempDb) -> u64 {
    disk::volume(db.store()).await.unwrap().free
}

/// The floors of `disk_free_min` that put free space `free` under the history guard (collection guard at 8/9 of it,
/// history guard at 10/9) and under the collection guard (at 8/3 of it), with the `bulk` of a calm tick and the guard of
/// each. The margins are 11% of the free space of the test host, far above what the other tests write meanwhile.
fn under_guards(free: u64) -> [(DiskFreeMin, Bulk, Disk); 2] {
    [
        (DiskFreeMin::Bytes(free / 3 * 2), Bulk::Days, Disk::History),
        (
            DiskFreeMin::Bytes(free.saturating_mul(2)),
            Bulk::Stop,
            Disk::Collection,
        ),
    ]
}

/// A table `flood` of the database with 601 active parts in its one partition: merges stopped, one part per insert
/// block.
async fn over_the_parts_limit(db: &TempDb) {
    let ch = db.clickhouse();
    ch.query("CREATE TABLE flood (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple()")
        .execute()
        .await
        .unwrap();
    ch.query("SYSTEM STOP MERGES flood")
        .execute()
        .await
        .unwrap();
    ch.query(
        "INSERT INTO flood SELECT number FROM numbers(601) SETTINGS max_block_size = 1, \
         max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0",
    )
    .execute()
    .await
    .unwrap();
}

// Property: with no session on the collect lock and no `governor` row, `go_ahead` runs one governor tick itself and
// writes its row: on calm engines `may_start`, and the row of that tick has no `collect` key, L 0 (no writer feeds
// it), cap and credit 0 (no history pool). Free disk under the history guard gives `days`, under the collection guard
// `stop`, each with its guard in the row, also over a fresh `may_start` row that no collect holds (hostile: a row
// left by a stopped collect, or written by hand, is no go-ahead then). A partition with 601 active parts gives `pause`
// with the reason of the parts limit.
// Source of truth: the collect-stopped exception of docs/spec/flow.md#governor ("the disk guards and the parts limit
// hold the same"; L 0 for the tick of a job), the thresholds of docs/spec/flow.md#disk (x 4/3, x 5/3) against the free
// space of system.disks, the parts made here (one per insert block while merges stop), the row by SQL.
#[tokio::test]
async fn go_ahead_without_collect() {
    let db = TempDb::new().await;
    assert!(!db.store().collect_locked().await.unwrap());
    assert_eq!(row::read(db.postgres()).await.unwrap(), None);
    let start = SystemTime::now();
    alone_may_start(&db, FREE).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(r.at >= start, "{:?} before {start:?}", r.at);
    assert_eq!(
        (r.bulk, r.guard, r.l, r.cap, r.credit),
        (Bulk::MayStart, Disk::None, Some(0.0), 0, 0)
    );
    let s = stages_by_sql(&db).await.unwrap();
    assert!(
        s.get("collect").is_none() && s.get("store").is_some() && s.get("transfer").is_some(),
        "{s}"
    );

    for (min, bulk, guard) in under_guards(free_space(&db).await) {
        // A delayed insert of another test gives `pause`, as in `alone_may_start`.
        let mut got = Bulk::Pause;
        for _ in 0..CALM_TRIES {
            row::upsert(db.postgres(), &row_at(SystemTime::now(), Bulk::MayStart))
                .await
                .unwrap();
            got = gov::go_ahead(db.store(), min).await;
            if got != Bulk::Pause {
                break;
            }
        }
        assert_eq!(got, bulk, "{min:?}");
        let r = row::read(db.postgres()).await.unwrap().unwrap();
        assert_eq!((r.bulk, r.guard), (bulk, guard), "{min:?}");
        assert!(r.reason.contains("guard"), "{}", r.reason);
    }

    over_the_parts_limit(&db).await;
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.bulk, r.p), (Bulk::Pause, Some(601.0)));
    assert!(r.reason.contains("parts 601 > 600"), "{}", r.reason);
}

// Property (differential): on the same engine state, the `bulk` of the tick without collect equals the `bulk` that
// collect's governor writes with live load 0 (its writer alive with no chain in flight, nothing received, a `collect`
// part sent), each from the state after a start: on calm engines (`may_start` at least once), under the history guard
// (`days` at least once), under the collection guard and over the parts limit. Only the delayed inserts, which are those
// of every test on the engine, can change between the two ticks; a pair whose rows read them apart is no same state, and
// the pair runs again.
// Source of truth: collect's governor itself (`Governor::new` with the history cap of a test and the same
// `disk_free_min`), on the engines that the tick without collect read; "the disk guards and the parts limit hold the
// same" of docs/spec/flow.md#governor.
#[tokio::test]
async fn go_ahead_alone_equals_collect_tick() {
    let db = TempDb::new().await;
    let free = free_space(&db).await;
    let mut cases = vec![(FREE, Bulk::MayStart)];
    cases.extend(under_guards(free).map(|(min, bulk, _)| (min, bulk)));
    cases.push((FREE, Bulk::Pause));
    for (i, (min, want)) in cases.into_iter().enumerate() {
        if i == 3 {
            over_the_parts_limit(&db).await;
        }
        let mut compared = false;
        for _ in 0..CALM_TRIES {
            let alone = gov::go_ahead(db.store(), min).await;
            let a = row::read(db.postgres()).await.unwrap().unwrap();
            let pool = Pool::new(MB, MAX, MB);
            let limits = Limits {
                disk_free_min: min,
                transfer_per_month: 0,
            };
            let (mut g, w) = governor_of(
                &pool,
                limits,
                Received::default(),
                metrics::StoreMetrics::default(),
            );
            w.collect.send_replace(serde_json::json!({"at_ms": 1}));
            let state = g.tick(db.store(), SystemTime::now()).await.unwrap();
            let c = row::read(db.postgres()).await.unwrap().unwrap();
            assert_eq!(state.bulk, c.bulk);
            assert!(
                c.stages.get("collect").is_some() && c.l == Some(0.0),
                "{c:?}"
            );
            if (a.delayed > 0) != (c.delayed > 0) {
                continue;
            }
            assert_eq!(alone, c.bulk, "{min:?}: {a:?} against {c:?}");
            if alone != want {
                // A delayed insert of another test gives both `pause`.
                assert_eq!(alone, Bulk::Pause, "{min:?}");
                continue;
            }
            compared = true;
            break;
        }
        assert!(
            compared,
            "{min:?}: no pair on one engine state in {CALM_TRIES}"
        );
    }
}

// Property: while a session holds the collect lock, `go_ahead` reads the row of collect and runs no tick: with no row
// it gives `pause` and writes none; a row 31 s old gives `pause` and stays as it was, on engines and a disk where a tick
// of its own would give `may_start`; a fresh `stop` row gives `stop` and stays as it was.
// Source of truth: docs/spec/flow.md#governor (bulk work reads the row; older than 30 s is no go-ahead; the exception
// holds only while no session holds the collect lock, pg_locks), the lock taken here, the row by SQL.
#[tokio::test]
async fn go_ahead_with_collect_reads_the_row() {
    let db = TempDb::new().await;
    let _collect = db.store().collect_lock().await.unwrap();
    assert!(db.store().collect_locked().await.unwrap());
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(row::read(db.postgres()).await.unwrap(), None, "no tick");

    let old = SystemTime::now() - Duration::from_secs(31);
    row::upsert(db.postgres(), &row_at(old, Bulk::MayStart))
        .await
        .unwrap();
    let written = row::read(db.postgres()).await.unwrap();
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(row::read(db.postgres()).await.unwrap(), written, "no tick");

    let at = SystemTime::now();
    row::upsert(db.postgres(), &row_at(at, Bulk::Stop))
        .await
        .unwrap();
    let written = row::read(db.postgres()).await.unwrap();
    let got = gov::go_ahead(db.store(), FREE).await;
    assert_eq!(row::read(db.postgres()).await.unwrap(), written, "no tick");
    if SystemTime::now().duration_since(at).unwrap_or_default() <= Duration::from_secs(30) {
        assert_eq!(got, Bulk::Stop);
    }
}

// Property: a tick without collect after a row of collect keeps the `collect` part of that row, by SQL, and makes the
// rest of the row new: its time, its `store` part, and no `commit_limit_ms`, which only the writer of collect has.
// Source of truth: docs/spec/flow.md#status ("a governor that no collect feeds (the tick of a job while collect is
// stopped) writes no collect key, and the upsert keeps the collect part of the row as it was"); collect's own
// governor writes the first row.
#[tokio::test]
async fn alone_tick_keeps_collect_part() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let m = metrics::StoreMetrics::default();
    let live = metrics::LaneLabel::of(Lane::Live);
    m.epoch_commit_limit_seconds.get_or_create(&live).set(5.0);
    let (mut g, w) = new_governor(&pool, m);
    let part = serde_json::json!({"at_ms": 7, "relays": {"collected": 3}});
    w.collect.send_replace(part.clone());
    g.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(
        (&s["collect"], &s["store"]["commit_limit_ms"]),
        (&part, &serde_json::json!(5_000))
    );

    gov::go_ahead(db.store(), FREE).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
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
// Source of truth: docs/spec/flow.md#status (the keys of `store`) and #disk (the 10 GB floor of `"auto"`), system.parts
// read here, the setting that `apply_engine_setting` left in system.tables, the values given to each governor.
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
    let governor = |disk_free_min| {
        let limits = Limits {
            disk_free_min,
            transfer_per_month: 0,
        };
        let pool = Pool::new(MB, MAX, MB);
        governor_of(
            &pool,
            limits,
            Received::default(),
            metrics::StoreMetrics::default(),
        )
    };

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
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.guard, Disk::None, "a prune with no refusal has no guard");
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

    ch.query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    collect
        .tick(db.store(), time(DEC_13_NOON + 20))
        .await
        .unwrap();
    assert_eq!(thresholds_of_row(&db).await, written, "an unread engine");
}

// Property (restricted): with no session on the collect lock, a tick whose row PostgreSQL refuses, and a tick that
// cannot read ClickHouse, give no go-ahead (`pause`) and leave the row as it was: no reader takes the result of a tick
// that is not in the row, or an unread engine, as a go-ahead.
// Source of truth: docs/spec/flow.md#governor (no signal from the engine is no proof of calm; the job goes ahead by the
// result of its tick, which is its row); the insert refused by a trigger, the ClickHouse database dropped for real.
#[tokio::test]
async fn go_ahead_alone_needs_its_row() {
    let db = TempDb::new().await;
    // Calm engines first, so the ticks below would give `may_start` but for their row.
    alone_may_start(&db, FREE).await;
    let written = row::read(db.postgres()).await.unwrap();
    db.refuse_insert_postgres("governor").await;
    // A tick that went ahead without its row would give `may_start` at nearly each try on these engines.
    for _ in 0..3 {
        assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    }
    assert_eq!(row::read(db.postgres()).await.unwrap(), written);
    db.allow_insert_postgres("governor").await;

    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    assert_eq!(gov::go_ahead(db.store(), FREE).await, Bulk::Pause);
    assert_eq!(row::read(db.postgres()).await.unwrap(), written);
}

// Property: history that used what has come of its quota gets the credit 0 whatever the engine says, and names the reason
// once; the rest of the state (bulk) follows the rule as without it.
// Source of truth: "When history has used what has come: credit 0 until the next half hour" of
// docs/spec/flow.md#transfer.
#[test]
fn used_traffic_cuts_the_credit() {
    let calm = sig(100, 0.5, 0.1);
    let going = state(400 * MB, Bulk::MayStart);
    let first = step(&calm, &going, MAX, &GUARDS, true);
    assert_eq!(first.state, state(0, Bulk::MayStart));
    let reason = first.reason.unwrap();
    assert!(reason.contains("transfer_per_month"), "{reason}");
    assert!(!reason.contains("+5%"), "{reason}");
    let again = step(&calm, &first.state, MAX, &GUARDS, true);
    assert_eq!((again.state, again.reason), (first.state, None));
    let free = step(&calm, &first.state, MAX, &GUARDS, false);
    assert_eq!(free.state.credit, 50 * MB);
}

/// 2026-12-13 12:00 UTC, in seconds: 19 days left in December, today included.
const DEC_13_NOON: u64 = 20_800 * 86_400 + 43_200;

/// The `transfer` object of the governor row.
async fn month_of_row(db: &TempDb) -> MonthCount {
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    serde_json::from_value(r.stages["transfer"].clone()).unwrap()
}

/// `credit_zero_since_ms` of the `store` part of the governor row, in seconds; `None` with no key.
async fn zero_since_of_row(db: &TempDb) -> Option<u64> {
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    let ms = r.stages["store"].get("credit_zero_since_ms")?;
    Some(ms.as_u64().unwrap() / 1000)
}

// Property: what the census received in the month, which it counts in its own row, counts in the month once, over the ticks and
// a restart of collect: the two together stop history at the cap. Bytes of the month before count nowhere. Source of truth:
// the sums, by hand.
#[tokio::test]
async fn the_census_counts_in_the_month() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let received = Received::default();
    let cap = 1_000 * MB;
    let governor = || {
        transfer_governor(
            &pool,
            cap,
            received.clone(),
            metrics::StoreMetrics::default(),
        )
    };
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
    received.history(5 * MB);
    let (mut g, _w) = governor();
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
        run(&mut g, &db, &[t]).await;
        assert_eq!(month_of_row(&db).await.used, used * MB, "{row:?}");
        t += 10;
    }
    let (mut g, _w) = governor();
    raise_credit(&mut g, &pool, &db, t).await;
    assert_eq!(month_of_row(&db).await.used, 36 * MB);

    census(december, 995 * MB).await;
    run(&mut g, &db, &[t + 300]).await;
    assert_eq!(pool.credit().get(), 0);
    assert_eq!(month_of_row(&db).await.used, cap);
}

// Property: the governor counts the bytes the sockets received into the month of its row; when history used the day's
// quota the credit is 0 on the pool; a new governor on the same database (a restart) keeps the bytes used and the
// spent day; the next UTC day gives a new quota and the credit rises again. While the credit is 0 the row says since
// which tick of this governor, and it says nothing once the credit is above 0.
// Source of truth: the formula of docs/spec/flow.md#transfer worked by hand (1.9 GB planned, 19 days left, no live
// yesterday: 100 MB a day); "The month's received bytes survive a restart" of issue #623.
#[tokio::test]
async fn transfer_survives_a_restart() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    // 99% of it is 1,900 MB.
    let cap = 1_919_191_919;
    let received = Received::default();
    let (mut g, _w) = transfer_governor(
        &pool,
        cap,
        received.clone(),
        metrics::StoreMetrics::default(),
    );
    received.live(7 * MB);
    let t = raise_credit(&mut g, &pool, &db, DEC_13_NOON).await;
    let m = month_of_row(&db).await;
    assert_eq!(
        (m.day, m.quota(cap), m.used, m.live_today),
        (20_800, 100 * MB, 7 * MB, 7 * MB)
    );
    assert_eq!(zero_since_of_row(&db).await, None);

    received.history(100 * MB);
    run(&mut g, &db, &[t]).await;
    assert_eq!(pool.credit().get(), 0);
    assert_eq!(zero_since_of_row(&db).await, Some(t));
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(r.reason.contains("transfer_per_month"), "{}", r.reason);
    assert_eq!(r.stages["store"]["quota_used"], true);
    assert_eq!(month_of_row(&db).await.used, 107 * MB);

    // A restart: a new governor and new counters on the same row.
    let received = Received::default();
    let (mut g, _w) = transfer_governor(
        &pool,
        cap,
        received.clone(),
        metrics::StoreMetrics::default(),
    );
    received.live(3 * MB);
    for at in [t + 10, t + 20, t + 30] {
        run(&mut g, &db, &[at]).await;
        assert_eq!(
            pool.credit().get(),
            0,
            "the spent day holds after the restart"
        );
        assert_eq!(zero_since_of_row(&db).await, Some(t + 10));
    }
    let m = month_of_row(&db).await;
    assert_eq!(
        (m.used, m.history_today, m.live_today),
        (110 * MB, 100 * MB, 10 * MB)
    );

    // Dec 14: (1,900 − 110) ÷ 18 − 10 = 89.44 MB, and history goes on.
    let dec_14 = 20_801 * 86_400 + 10;
    raise_credit(&mut g, &pool, &db, dec_14).await;
    let m = month_of_row(&db).await;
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
    assert_eq!(zero_since_of_row(&db).await, None);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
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
// keys keeps the part and drops the rest. Source of truth: docs/spec/flow.md#status ("the bytes of the active record
// parts"; "a governor that no collect feeds writes no collect key, and the upsert keeps the collect part"), the rows
// by SQL, system.parts, system.tables and system.disks.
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

    let pool = Pool::new(MB, MAX, MB);
    let received = Received::default();
    let (mut g, w) =
        transfer_governor(&pool, 0, received.clone(), metrics::StoreMetrics::default());
    // A first row from a `null` value.
    received.live(7 * MB);
    g.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert!(s.get("collect").is_none(), "{s}");
    assert_eq!(
        s["store"],
        serde_json::json!({"tables_bytes": tables, "volume_bytes": volume, "disk_free_min_bytes": 0, "wanted_max": 0, "credit_cut": "start",
            "most_parts": {"table": "tags", "partition": "0"}, "tables": of_each,
            "months": {"count": 1, "events_bytes": events, "sightings_bytes": 0,
                       "oldest": [{"month": "before 2020", "events_bytes": events, "sightings_bytes": 0}]}})
    );
    assert_eq!(month_of_row(&db).await.used, 7 * MB);

    let v1 = serde_json::json!({"at_ms": 1, "relays": {"collected": 3}, "history": null});
    w.collect.send_replace(v1.clone());
    g.tick(db.store(), time(DEC_13_NOON + 10)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v1);
    w.collect.send_replace(serde_json::Value::Null);
    g.tick(db.store(), time(DEC_13_NOON + 20)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v1);
    let v2 = serde_json::json!({"at_ms": 2});
    w.collect.send_replace(v2.clone());
    g.tick(db.store(), time(DEC_13_NOON + 30)).await.unwrap();
    assert_eq!(stages_by_sql(&db).await.unwrap()["collect"], v2);
    // The last value before the sender drops, sent after the last tick, is written at the next tick.
    let v3 = serde_json::json!({"at_ms": 3});
    w.collect.send_replace(v3.clone());
    drop(w);
    g.tick(db.store(), time(DEC_13_NOON + 40)).await.unwrap();
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, &r.stages["collect"]), (time(DEC_13_NOON + 40), &v3));
    g.tick(db.store(), time(DEC_13_NOON + 45)).await.unwrap();
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, &r.stages["collect"]), (time(DEC_13_NOON + 45), &v3));

    // A restart: a new governor, whose collect has sent nothing yet.
    let received = Received::default();
    let (mut g, _w) =
        transfer_governor(&pool, 0, received.clone(), metrics::StoreMetrics::default());
    received.live(3 * MB);
    g.tick(db.store(), time(DEC_13_NOON + 50)).await.unwrap();
    let s = stages_by_sql(&db).await.unwrap();
    assert_eq!(s["collect"], v3);
    assert_eq!(s["store"]["tables_bytes"], tables);
    assert_eq!(month_of_row(&db).await.used, 10 * MB);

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
        let (mut g, _w) = transfer_governor(
            &pool,
            0,
            Received::default(),
            metrics::StoreMetrics::default(),
        );
        g.tick(db.store(), time(DEC_13_NOON + 70)).await.unwrap();
        let s = stages_by_sql(&db).await.unwrap();
        assert!(s.get("collect").is_none(), "{odd}: {s}");
        assert_eq!(month_of_row(&db).await.used, 0, "{odd}: a new month");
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

/// The engine count of `sql`, one of `DELAYED` and `REFUSED`, now.
async fn counter(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// A tick at `at`, with the count `sql` read by the test just before and just after it; `stages.store` of its row.
async fn counted_tick(
    g: &mut Governor,
    db: &TempDb,
    at: u64,
    sql: &str,
) -> (u64, u64, serde_json::Value) {
    let before = counter(db, sql).await;
    g.tick(db.store(), time(at)).await.unwrap();
    let after = counter(db, sql).await;
    let store = stages_by_sql(db).await.unwrap()["store"].clone();
    (before, after, store)
}

/// The inserts that the engine delayed since its start (a missing row means 0).
const DELAYED: &str = "SELECT sumIf(value, event = 'DelayedInserts') FROM system.events";
/// The inserts that the engine refused since its start: `RejectedInserts` (too many parts) and the errors
/// `NOT_ENOUGH_SPACE` that this server raised (free disk), one per refused insert (a missing row means 0).
const REFUSED: &str = "SELECT e.parts + r.disk FROM \
    (SELECT sumIf(value, event = 'RejectedInserts') AS parts FROM system.events) AS e CROSS JOIN \
    (SELECT sumIf(value, name = 'NOT_ENOUGH_SPACE' AND remote = 0) AS disk FROM system.errors) AS r";

// Property: `stages.store.delayed_inserts` of a row is the growth of the engine counter `DelayedInserts` since the
// tick before, and the column `delayed` is the counter itself. The test delays 3 inserts of its own between two
// ticks; other tests on the engine can delay inserts too, so the value must lie between the growth seen from just
// after the tick before to just before this one, and from just before the tick before to just after this one: equal
// when nothing else moved the counter. A tick with no delayed insert writes 0 (the test ticks until no other test
// moved the counter across a tick). The first tick, which has only the base of the difference, and a tick that cannot
// read the engine write no key, so `status` reads no value rather than a false 0.
// Source of truth: `system.events` read by the test around each tick; ClickHouse delays an insert into a partition
// with at least `parts_to_delay_insert` active parts; docs/spec/flow.md#status (`delayed_inserts`, the delayed
// inserts of its tick: the column `delayed` is the engine counter) and #governor (the difference of the last value).
#[tokio::test]
async fn store_part_has_delayed_inserts() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query(
        "CREATE TABLE slow (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple() \
         SETTINGS parts_to_delay_insert = 1, parts_to_throw_insert = 1000, max_delay_to_insert = 1",
    )
    .execute()
    .await
    .unwrap();
    ch.query("SYSTEM STOP MERGES slow").execute().await.unwrap();
    // The first part: no part was there, so no delay.
    ch.query("INSERT INTO slow VALUES (0)")
        .execute()
        .await
        .unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, _w) = new_governor(&pool, metrics::StoreMetrics::default());

    let (mut before, mut after, store) = counted_tick(&mut g, &db, DEC_13_NOON, DELAYED).await;
    assert!(
        store.get("delayed_inserts").is_none(),
        "first tick: {store}"
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    let column = u64::try_from(r.delayed).unwrap();
    assert!(
        (before..=after).contains(&column),
        "{column} not in {before}..={after}"
    );

    // 3 inserts, each into a partition with at least 1 active part: 3 delays.
    for x in 1..=3 {
        ch.query(&format!("INSERT INTO slow VALUES ({x})"))
            .execute()
            .await
            .unwrap();
    }
    let mut t = DEC_13_NOON + 10;
    let (b, a, store) = counted_tick(&mut g, &db, t, DELAYED).await;
    let got = store["delayed_inserts"].as_u64().unwrap();
    assert!(
        b - after >= 3,
        "the 3 own delays are not counted: {b} - {after}"
    );
    assert!(
        (b - after..=a - before).contains(&got),
        "{got} not in {}..={}",
        b - after,
        a - before
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    let column = u64::try_from(r.delayed).unwrap();
    assert!((b..=a).contains(&column), "{column} not in {b}..={a}");
    (before, after) = (b, a);

    // Ticks with no delayed insert of this test, until one in which no other test delayed one either.
    let mut quiet = false;
    for _ in 0..50 {
        t += 10;
        let (b, a, store) = counted_tick(&mut g, &db, t, DELAYED).await;
        let got = store["delayed_inserts"].as_u64().unwrap();
        assert!(
            (b - after..=a - before).contains(&got),
            "{got} not in {}..={}",
            b - after,
            a - before
        );
        quiet = a == before;
        (before, after) = (b, a);
        if quiet {
            assert_eq!(got, 0, "{store}");
            break;
        }
    }
    assert!(quiet, "other tests delayed inserts across 50 ticks");

    // An engine that cannot be read: no key.
    ch.query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    g.tick(db.store(), time(t + 10)).await.unwrap();
    let store = stages_by_sql(&db).await.unwrap()["store"].clone();
    assert!(store.get("delayed_inserts").is_none(), "unread: {store}");
    assert!(store.get("tables_bytes").is_some(), "{store}");
}

/// `n` inserts into `table`, each refused by the engine with `TOO_MANY_PARTS` (code 252): an insert that passes fails.
async fn refuse(db: &TempDb, table: &str, n: u64) {
    for x in 0..n {
        let e = db
            .clickhouse()
            .query(&format!("INSERT INTO {table} VALUES ({x})"))
            .execute()
            .await
            .unwrap_err();
        assert!(e.to_string().contains("Code: 252"), "{e}");
    }
}

/// `rejected_inserts` of `store`, or `None` when the key is absent; a key that is no count fails.
fn rejected_key(store: &serde_json::Value) -> Option<u64> {
    store
        .get("rejected_inserts")
        .map(|v| v.as_u64().unwrap_or_else(|| panic!("{store}")))
}

// Property: `stages.store.rejected_inserts` of a row is the growth of the inserts that the engine refused (`REFUSED`)
// since the tick before, and the column `rejected` is that count itself. The test makes ClickHouse refuse 3 inserts of its own
// between two ticks (an insert into a partition with at least `parts_to_throw_insert` active parts). Other tests on the
// engine can refuse inserts too, so the value lies between the growth seen from just after the tick before to just
// before this one, and from just before the tick before to just after this one (the window rule of
// `store_part_has_delayed_inserts`). A tick with no refusal writes 0 (the test ticks until no other test moved the
// counter across a tick), so `InsertRejected` ends after a refusal. The first tick, which has only the base of the
// difference, and a tick that cannot read the engine (its database dropped) write no key.
// Race: a second governor that starts after a refusal (collect killed between the refusal and its count, then started
// again) writes no key at its first tick, never the refusal as a count of its own; the column `rejected` of its row
// holds the counter with the refusal in it. Two governors that tick in turn each write the growth since their own tick
// before. Restricted: a governor on the store of the ClickHouse user `collect` counts a refusal with its own grants.
// Source of truth: `system.events` and `system.errors` read by the test around each tick and the refusals that the
// test caused (each answered with code 252); docs/spec/flow.md#status (`rejected_inserts`, the rejected inserts of its tick; the column
// `rejected` is the engine counter) and #governor (the difference of the last value).
#[tokio::test]
async fn store_part_has_rejected_inserts() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query(
        "CREATE TABLE refuse (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple() \
         SETTINGS parts_to_throw_insert = 1, parts_to_delay_insert = 1",
    )
    .execute()
    .await
    .unwrap();
    ch.query("SYSTEM STOP MERGES refuse")
        .execute()
        .await
        .unwrap();
    ch.query("INSERT INTO refuse VALUES (0)")
        .execute()
        .await
        .unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, _w) = new_governor(&pool, metrics::StoreMetrics::default());
    let column = |r: &row::Governor| u64::try_from(r.rejected).unwrap();

    let mut t = DEC_13_NOON;
    let (mut before, mut after, store) = counted_tick(&mut g, &db, t, REFUSED).await;
    assert_eq!(rejected_key(&store), None, "first tick: {store}");
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!((before..=after).contains(&column(&r)), "{r:?}");

    refuse(&db, "refuse", 3).await;
    t += 10;
    let (b, a, store) = counted_tick(&mut g, &db, t, REFUSED).await;
    assert!(
        b - after >= 3,
        "the 3 own refusals are not counted: {b} - {after}"
    );
    let got = rejected_key(&store).unwrap();
    assert!(
        (b - after..=a - before).contains(&got),
        "{got} not in {}..={}",
        b - after,
        a - before
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(
        (b..=a).contains(&column(&r)),
        "{} not in {b}..={a}",
        r.rejected
    );
    (before, after) = (b, a);

    // Ticks with no refusal of this test, until one in which no other test refused an insert either: 0.
    let mut quiet = false;
    for _ in 0..50 {
        t += 10;
        let (b, a, store) = counted_tick(&mut g, &db, t, REFUSED).await;
        let got = rejected_key(&store).unwrap();
        assert!(
            (b - after..=a - before).contains(&got),
            "{got} not in {}..={}",
            b - after,
            a - before
        );
        quiet = a == before;
        (before, after) = (b, a);
        if quiet {
            assert_eq!(got, 0, "{store}");
            break;
        }
    }
    assert!(quiet, "other tests refused inserts across 50 ticks");

    // The race: a refusal, then a new governor ticks before the old one counted it. No key; the column has it.
    refuse(&db, "refuse", 1).await;
    let (mut second, _sw) = new_governor(&pool, metrics::StoreMetrics::default());
    t += 3;
    let (b2, a2, store) = counted_tick(&mut second, &db, t, REFUSED).await;
    assert_eq!(
        rejected_key(&store),
        None,
        "first tick of the second: {store}"
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(column(&r) > after, "{} <= {after}", r.rejected);
    // The two in turn: the old one counts the refusal from its own base, the second only what came after its own.
    t += 3;
    let (b, a, store) = counted_tick(&mut g, &db, t, REFUSED).await;
    let got = rejected_key(&store).unwrap();
    assert!(b - after >= 1, "{b} - {after}");
    assert!(
        (b - after..=a - before).contains(&got),
        "{got} not in {}..={}",
        b - after,
        a - before
    );
    t += 3;
    let (b, a, store) = counted_tick(&mut second, &db, t, REFUSED).await;
    let got = rejected_key(&store).unwrap();
    assert!(
        (b - a2..=a - b2).contains(&got),
        "{got} not in {}..={}",
        b - a2,
        a - b2
    );

    // Restricted: the governor of collect reads the counters as the ClickHouse user `collect`, with its grants.
    let collect = db.store_as("collect").await;
    let (mut as_collect, _cw) = new_governor(&pool, metrics::StoreMetrics::default());
    t += 3;
    as_collect.tick(&collect, time(t)).await.unwrap();
    refuse(&db, "refuse", 1).await;
    t += 3;
    as_collect.tick(&collect, time(t)).await.unwrap();
    let store = stages_by_sql(&db).await.unwrap()["store"].clone();
    assert!(rejected_key(&store).unwrap() >= 1, "as collect: {store}");

    // An engine that cannot be read: no key, the column keeps the last counter.
    ch.query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    g.tick(db.store(), time(t + 10)).await.unwrap();
    let store = stages_by_sql(&db).await.unwrap()["store"].clone();
    assert_eq!(rejected_key(&store), None, "unread: {store}");
    assert!(store.get("tables_bytes").is_some(), "{store}");
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(column(&r) > after, "the column keeps the counter: {r:?}");
}

/// `n` inserts into `table`, each refused by the engine for free disk with `NOT_ENOUGH_SPACE` (code 243): an insert
/// that passes fails.
async fn refuse_for_disk(db: &TempDb, table: &str, n: u64) {
    for x in 0..n {
        let e = db
            .clickhouse()
            .query(&format!("INSERT INTO {table} VALUES ({x})"))
            .execute()
            .await
            .unwrap_err();
        assert!(e.to_string().contains("Code: 243"), "{e}");
    }
}

// Property: an insert that ClickHouse refuses for free disk (code 243, `NOT_ENOUGH_SPACE`, which leaves
// `RejectedInserts` as it was) is a rejected insert: `stages.store.rejected_inserts` of the tick after it, the column
// `rejected` and `bb_store_inserts_rejected_total` count each such refusal, and each refusal for too many parts
// (code 252) still counts. The test refuses 3 inserts for free disk (a table whose `min_free_disk_bytes_to_perform_insert`
// is above any free disk) and 2 for parts between two ticks. Other tests on the engine can refuse inserts too, so the
// value lies in the window of `store_part_has_rejected_inserts`, of the refusals read by the test just before and just
// after each tick (`REFUSED`). Restricted: the governor runs on the store of the ClickHouse user `collect`, which reads
// only the columns `name`, `value` and `remote` of `system.errors`. Source of truth: the refusals that ClickHouse
// answered (codes 243 and 252), and `system.events` and `system.errors` read by the test around each tick;
// docs/spec/flow.md#governor (the signal `rejected`).
#[tokio::test]
async fn refusal_for_free_disk_is_rejected() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for sql in [
        "CREATE TABLE no_space (x UInt64) ENGINE = MergeTree ORDER BY x \
         SETTINGS min_free_disk_bytes_to_perform_insert = 18446744073709551615",
        "CREATE TABLE refuse (x UInt64) ENGINE = MergeTree ORDER BY x PARTITION BY tuple() \
         SETTINGS parts_to_throw_insert = 1, parts_to_delay_insert = 1",
        "SYSTEM STOP MERGES refuse",
        "INSERT INTO refuse VALUES (0)",
    ] {
        ch.query(sql).execute().await.unwrap();
    }
    let collect = db.store_as("collect").await;
    let pool = Pool::new(MB, MAX, MB);
    let mut registry = Registry::default();
    let (mut g, _w) = new_governor(&pool, metrics::register(&mut registry));
    let mut t = DEC_13_NOON;
    let tick = async |g: &mut Governor, t: u64| {
        let before = counter(&db, REFUSED).await;
        g.tick(&collect, time(t)).await.unwrap();
        let after = counter(&db, REFUSED).await;
        let r = row::read(db.postgres()).await.unwrap().unwrap();
        let store = stages_by_sql(&db).await.unwrap()["store"].clone();
        (
            before,
            after,
            u64::try_from(r.rejected).unwrap(),
            rejected_key(&store),
        )
    };
    let (mut before, mut after, column, key) = tick(&mut g, t).await;
    assert_eq!(key, None, "first tick");
    assert!(
        (before..=after).contains(&column),
        "{column} not in {before}..={after}"
    );

    refuse_for_disk(&db, "no_space", 3).await;
    refuse(&db, "refuse", 2).await;
    t += 10;
    let (b, a, column, key) = tick(&mut g, t).await;
    assert!(
        b - after >= 5,
        "the 5 own refusals are not counted: {b} - {after}"
    );
    let got = key.unwrap();
    assert!(
        (b - after..=a - before).contains(&got),
        "{got} not in {}..={}",
        b - after,
        a - before
    );
    assert!((b..=a).contains(&column), "{column} not in {b}..={a}");
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    assert!(
        text.contains(&format!("\nbb_store_inserts_rejected_total {got}\n")),
        "{got}: {text}"
    );
    (before, after) = (b, a);

    // Ticks with no refusal of this test, until one in which no other test refused an insert either: 0.
    let mut quiet = false;
    for _ in 0..50 {
        t += 10;
        let (b, a, _, key) = tick(&mut g, t).await;
        let got = key.unwrap();
        assert!(
            (b - after..=a - before).contains(&got),
            "{got} not in {}..={}",
            b - after,
            a - before
        );
        quiet = a == before;
        (before, after) = (b, a);
        if quiet {
            assert_eq!(got, 0);
            break;
        }
    }
    assert!(quiet, "other tests refused inserts across 50 ticks");
}
