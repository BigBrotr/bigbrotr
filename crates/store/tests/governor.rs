//! The governor: the rule as case tables without engines, and the signals read from a real ClickHouse and PostgreSQL
//! (docs/spec/flow.md#governor, docs/spec/flow.md#give-up-order).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::governor::{
    self as gov, Bulk, Disk, EPOCH_MIN, Governor, Guards, Live, Signals, State, step,
};
use bigbrotr_store::metrics;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use prometheus_client::registry::Registry;
use tokio::sync::{mpsc, watch};

const GB: u64 = 1_000_000_000;
/// The cap of the worked example: 1 GB, so +5% is 50 MB and 1% is 10 MB.
const MAX: u64 = GB;
const MB: u64 = 1_000_000;

/// The thresholds of the table of docs/spec/flow.md#disk with `disk_free_min` = 180 GB: collection 240 GB, history
/// 300 GB, resume 12 GB above a guard.
const GUARDS: Guards = Guards {
    collection: 240 * GB,
    history: 300 * GB,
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
        wanted: 0,
    }
}

fn state(credit: u64, epoch_s: u64, bulk: Bulk) -> State {
    State {
        credit,
        epoch: Duration::from_secs(epoch_s),
        bulk,
        ..State::START
    }
}

// Property: each branch of the rule gives the state the spec names for it: calm adds 5% of the cap (up to the cap)
// and lets bulk start, the dead band changes nothing, each hot signal alone halves, P > 600 stops history and bulk,
// a halving below 1% of the cap is 0 and pauses bulk, a calm tick with a long epoch halves the epoch first.
// Source of truth: the sketch and the credit law of docs/spec/flow.md#governor; thresholds 150/300/600 parts,
// 0.7/0.9 merges, 0.25/0.5 chain, delayed > 0, wanted > 5,000,000.
#[test]
fn decide() {
    let calm = sig(100, 0.5, 0.1);
    let at = |c| state(c, 2, Bulk::MayStart);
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
            "dead band by merges",
            with(|s| s.merge_pool = 0.8),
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
            State::START,
        ),
        (
            "hot by parts",
            with(|s| s.parts = 301),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "hot by merges",
            with(|s| s.merge_pool = 0.91),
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
            "hot by wanted",
            with(|s| s.wanted = 5_000_001),
            at(400 * MB),
            at(200 * MB),
        ),
        (
            "wanted at the limit",
            with(|s| s.wanted = 5_000_000),
            at(400 * MB),
            at(450 * MB),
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
            state(0, 2, Bulk::Pause),
        ),
        (
            "P > 600",
            with(|s| s.parts = 601),
            at(MAX),
            state(0, 2, Bulk::Pause),
        ),
        (
            "P = 600 is hot only",
            with(|s| s.parts = 600),
            at(MAX),
            at(500 * MB),
        ),
        (
            "calm halves the epoch first",
            calm,
            state(0, 8, Bulk::Pause),
            state(0, 4, Bulk::Pause),
        ),
        (
            "the epoch never goes below 2 s",
            calm,
            State {
                epoch: Duration::from_millis(2_500),
                ..State::START
            },
            State::START,
        ),
    ];
    for (name, s, now, want) in cases {
        assert_eq!(gov::decide(&s, &now, MAX, &GUARDS), want, "{name}");
    }
}

// Property: the caller doubles the epoch when the credit is 0 and P > 300 for two ticks in a row, up to 10 s; one
// such tick, or a second tick with P <= 300, does not double. Calm ticks halve the epoch back to 2 s before the
// credit rises.
// Source of truth: "The caller remembers the previous tick" and "Epoch return" of docs/spec/flow.md#governor.
#[test]
fn decide_epoch_rule() {
    let hot = sig(400, 0.95, 0.3);
    let zero = state(0, 2, Bulk::Pause);
    let first = step(&hot, &zero, false, MAX, &GUARDS);
    assert_eq!((first.state.epoch, first.pressed), (EPOCH_MIN, true));
    let mut now = first.state;
    for want in [4, 8, 10, 10] {
        let s = step(&hot, &now, true, MAX, &GUARDS);
        assert_eq!(s.state.epoch, Duration::from_secs(want));
        now = s.state;
    }
    // A pressed tick, then one at 300 parts: no doubling.
    let s = step(&sig(300, 0.95, 0.3), &zero, true, MAX, &GUARDS);
    assert_eq!((s.state.epoch, s.pressed), (EPOCH_MIN, false));
    // Credit above 0 after the halving: not pressed.
    let s = step(
        &hot,
        &state(400 * MB, 2, Bulk::MayStart),
        true,
        MAX,
        &GUARDS,
    );
    assert_eq!((s.state.epoch, s.pressed), (EPOCH_MIN, false));
    // Back: 10 s, 5 s, 2.5 s, 2 s, then the credit.
    let calm = sig(100, 0.5, 0.1);
    let mut now = state(0, 10, Bulk::Pause);
    for want in [5_000, 2_500, 2_000] {
        now = step(&calm, &now, false, MAX, &GUARDS).state;
        assert_eq!((now.epoch.as_millis(), now.credit), (want, 0));
    }
    now = step(&calm, &now, false, MAX, &GUARDS).state;
    assert_eq!(now, state(50 * MB, 2, Bulk::MayStart));
}

/// tick, P, M, L, credit after, epoch after in s, bulk after, a word of the reason when the state changed.
type Tick = (u32, u64, f64, f64, u64, u64, Bulk, Option<&'static str>);

// Property: the worked example gives, tick by tick, the credit, the epoch and the import state of its table, and the
// log reasons of its lines.
// Source of truth: the table "Worked example" and its log lines in docs/spec/flow.md#give-up-order (cap 1 GB);
// the ranges of ticks 1-2, 4-8 and 12-14 are filled inside the ranges of the table.
#[test]
fn decide_worked_example() {
    let table: [Tick; 18] = [
        (0, 92, 0.41, 0.17, MAX, 2, Bulk::MayStart, Some("+5%")),
        (1, 164, 0.66, 0.19, MAX, 2, Bulk::MayStart, None),
        (2, 238, 0.84, 0.22, MAX, 2, Bulk::MayStart, None),
        (
            3,
            312,
            0.93,
            0.26,
            500 * MB,
            2,
            Bulk::MayStart,
            Some("halve: parts 312 > 300, merges 0.93 > 0.9"),
        ),
        (
            4,
            356,
            0.95,
            0.30,
            250 * MB,
            2,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            5,
            380,
            0.96,
            0.32,
            125 * MB,
            2,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            6,
            410,
            0.97,
            0.33,
            62_500_000,
            2,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            7,
            430,
            0.97,
            0.35,
            31_250_000,
            2,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            8,
            452,
            0.98,
            0.36,
            15_625_000,
            2,
            Bulk::MayStart,
            Some("halve"),
        ),
        (
            9,
            461,
            0.98,
            0.37,
            0,
            2,
            Bulk::Pause,
            Some("halve below 1% of max"),
        ),
        (
            10,
            433,
            0.97,
            0.31,
            0,
            4,
            Bulk::Pause,
            Some("credit 0 and parts 433 > 300 for 2 ticks"),
        ),
        (
            11,
            362,
            0.93,
            0.22,
            0,
            8,
            Bulk::Pause,
            Some("credit 0 and parts 362 > 300 for 2 ticks"),
        ),
        (12, 288, 0.88, 0.12, 0, 8, Bulk::Pause, None),
        (13, 220, 0.80, 0.10, 0, 8, Bulk::Pause, None),
        (14, 163, 0.72, 0.09, 0, 8, Bulk::Pause, None),
        (
            15,
            141,
            0.67,
            0.09,
            0,
            4,
            Bulk::Pause,
            Some("calm: parts 141, merges 0.67, chain 0.09"),
        ),
        (16, 128, 0.61, 0.14, 0, 2, Bulk::Pause, Some("calm")),
        (17, 119, 0.58, 0.16, 50 * MB, 2, Bulk::MayStart, Some("+5%")),
    ];
    // Before tick 0 the credit is at the cap and the import has not started.
    let mut now = state(MAX, 2, Bulk::Pause);
    let mut pressed = false;
    for (tick, p, m, l, credit, epoch, bulk, reason) in table {
        let s = step(&sig(p, m, l), &now, pressed, MAX, &GUARDS);
        assert_eq!(s.state, state(credit, epoch, bulk), "tick {tick}");
        match (reason, &s.reason) {
            (None, None) => {}
            (Some(want), Some(got)) => assert!(got.contains(want), "tick {tick}: {got}"),
            (want, got) => panic!("tick {tick}: reason {got:?}, want {want:?}"),
        }
        now = s.state;
        pressed = s.pressed;
    }
}

// Property: past the history guard live is `sole_closed`, the credit 0 and bulk paused, whatever the parts; at the
// collection guard live is `closed` and bulk `stop`; a guard holds until free space is above it by the resume
// margin, and is then left in the give-up order (collection, then history, then none).
// Source of truth: the rule and the live and bulk states of docs/spec/flow.md#governor, the threshold table and
// the resume margin of docs/spec/flow.md#disk (180 GB: guards at 300 and 240 GB, margin 12 GB).
#[test]
fn sole_source_closes_first() {
    let free = |gb: u64| Signals {
        disk_free: gb * GB,
        ..sig(100, 0.5, 0.1)
    };
    let full = state(MAX, 2, Bulk::MayStart);
    // (free GB, the guard before, the state after)
    let sole = State {
        live: Live::SoleClosed,
        disk: Disk::History,
        ..state(0, 2, Bulk::Pause)
    };
    let closed = State {
        live: Live::Closed,
        disk: Disk::Collection,
        ..state(0, 2, Bulk::Stop)
    };
    let cases = [
        (299, full, sole),
        (300, full, full),
        (311, sole, sole),
        (312, sole, state(50 * MB, 2, Bulk::MayStart)),
        (239, sole, closed),
        (239, full, closed),
        (251, closed, closed),
        (252, closed, sole),
        (400, closed, state(50 * MB, 2, Bulk::MayStart)),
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
    let reason = step(&free(299), &full, false, MAX, &GUARDS).reason.unwrap();
    assert!(reason.contains("history guard"), "{reason}");
    let reason = step(&free(239), &sole, false, MAX, &GUARDS).reason.unwrap();
    assert!(reason.contains("collection guard"), "{reason}");
}

/// A governor on its own pools, with guards that a test disk never reaches.
fn new_governor(pool: &Pool, m: metrics::StoreMetrics) -> (Governor, watch::Receiver<Duration>) {
    let (_chain_tx, chain_rx) = mpsc::channel(16);
    let (epoch_tx, epoch_rx) = watch::channel(Duration::ZERO);
    let guards = Guards {
        collection: 0,
        history: 0,
        resume: 0,
    };
    let g = Governor::new(pool.credit(), MAX, guards, chain_rx, epoch_tx, m);
    (g, epoch_rx)
}

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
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
// reason; the epoch stays 2 s on the writer's channel.
// Source of truth: the number of insert blocks (one part each while merges stop) and the credit law of
// docs/spec/flow.md#governor.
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
    let (mut g, epoch_rx) = new_governor(&pool, metrics::register(&mut registry));
    assert_eq!(*epoch_rx.borrow(), EPOCH_MIN);

    // Calm ticks raise the credit from 0. The merge pool is shared with every other test on the engine: a busy
    // moment can make one tick a dead band, so the credit rises within a few ticks.
    let mut t = 1_000;
    while pool.credit().get() == 0 && t < 1_020 {
        run(&mut g, &db, &[t]).await;
        t += 1;
    }
    let before = pool.credit().get();
    assert!(before > 0, "no calm tick in 20: the engine is busy");

    // 320 one-row insert blocks in one statement: each block is a part, as 320 statements would give, in 0.1 s
    // instead of 20 s.
    ch.query(
        "INSERT INTO flood SELECT number FROM numbers(320) SETTINGS max_block_size = 1, \
         max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0",
    )
    .execute()
    .await
    .unwrap();
    run(&mut g, &db, &[t]).await;

    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.at, time(t));
    assert_eq!(r.credit, i64::try_from(before / 2).unwrap());
    assert_eq!(
        (r.cap, r.epoch_ms, r.p),
        (i64::try_from(MAX).unwrap(), 2_000, Some(320.0))
    );
    assert_eq!(
        (r.live, r.bulk, r.guard),
        (Live::Reading, Bulk::MayStart, Disk::None)
    );
    assert!(
        r.reason.contains("halve") && r.reason.contains("parts 320 > 300"),
        "{}",
        r.reason
    );
    assert_eq!(*epoch_rx.borrow(), EPOCH_MIN);

    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    assert!(
        text.contains("bb_store_parts_max{table=\"flood\"} 320\n"),
        "{text}"
    );
    for name in [
        "bb_store_governor_credit_ratio",
        "bb_store_epoch_seconds",
        "bb_store_parts_max",
        "bb_store_merge_pool_ratio",
        "bb_store_inserts_delayed_total",
        "bb_store_inserts_rejected_total",
        "bb_store_wanted_rows",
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
    assert!(text.contains("bb_store_epoch_seconds 2.0\n"), "{text}");
}

// Property: a tick that cannot read ClickHouse halves the credit (no signal is no proof of calm), still writes the
// row with P, M and L unknown, and names the reason.
// Source of truth: the transient engine error row of docs/spec/code.md (the governor lowers the credit); the
// ClickHouse database is dropped for real, so every read of the governor fails.
#[tokio::test]
async fn engine_unreadable_halves() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let (mut g, _epoch) = new_governor(&pool, metrics::StoreMetrics::default());
    let mut t = 2_000;
    while pool.credit().get() == 0 && t < 2_020 {
        run(&mut g, &db, &[t]).await;
        t += 1;
    }
    let before = pool.credit().get();
    assert!(before > 0, "no calm tick in 20: the engine is busy");

    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    run(&mut g, &db, &[t]).await;

    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, r.p, r.m, r.l), (time(t), None, None, None));
    assert!(r.reason.contains("engine read failed"), "{}", r.reason);
}
