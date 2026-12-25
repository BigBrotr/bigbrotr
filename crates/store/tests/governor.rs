//! The governor: the rule as case tables without engines, and the signals read from a real ClickHouse and PostgreSQL
//! (docs/spec/flow.md#governor, docs/spec/flow.md#give-up-order).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::disk::{self, DiskFreeMin, Guards};
use bigbrotr_store::governor::{
    self as gov, Bulk, ChainTimes, Disk, EPOCH_MIN, Governor, Limits, Live, Neg, Signals, State,
    WANTED_MAX, step,
};
use bigbrotr_store::metrics;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::transfer::{MonthCount, Received};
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
        wanted: 0,
        chain_floor: gov::EPOCH_MIN,
    }
}

/// A state after a read of `wanted` under its bound.
fn state(credit: u64, epoch_s: u64, bulk: Bulk) -> State {
    State {
        credit,
        epoch: Duration::from_secs(epoch_s),
        bulk,
        neg: Neg::MayStart,
        ..State::START
    }
}

/// `now` with new NIP-77 sessions held.
fn held(now: State) -> State {
    State {
        neg: Neg::Hold,
        ..now
    }
}

// Property: each branch of the rule gives the state the spec names for it: calm adds 5% of the cap (up to the cap)
// and lets bulk start, the dead band changes nothing, each hot signal alone halves, P > 600 stops history and bulk,
// a halving below 1% of the cap is 0 and pauses bulk, a calm tick with a long epoch halves the epoch first. The
// first read after the start lets NIP-77 sessions start when `wanted` is under its bound.
// Source of truth: the sketch and the credit law of docs/spec/flow.md#governor; thresholds 150/300/600 parts,
// 0.7/0.9 merges, 0.25/0.5 chain, delayed > 0.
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
            state(0, 2, Bulk::Pause),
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
            state(0, 2, Bulk::Pause),
        ),
    ];
    for (name, s, now, want) in cases {
        assert_eq!(
            gov::decide(&s, &now, MAX, WANTED_MAX, &GUARDS),
            want,
            "{name}"
        );
    }
}

// Property: `wanted` above its bound holds new NIP-77 sessions and never lowers the credit: with every other signal
// calm the credit rises by 5% of the cap, also from 0, so the body fetch that lowers `wanted` gets credit; the other
// signals act as without it; at or under the bound sessions may start again. A lower bound acts the same at its own
// value. Each change of the hold names its reason; a tick that changes nothing has none.
// Source of truth: docs/spec/flow.md#governor (the rule, `neg`) and row 11 of the limits table of docs/spec/flow.md
// (5,000,000 rows); the staging state of #1783 (credit 0 for 3 h at 5,274,600 rows: before this rule a calm tick there
// gave credit 0, after it 50 MB).
#[test]
fn wanted_holds_nip77_not_the_credit() {
    let calm = sig(100, 0.5, 0.1);
    let at = |c| state(c, 2, Bulk::MayStart);
    let with = |parts: u64, wanted: u64| Signals {
        parts,
        wanted,
        ..calm
    };
    let no_other = State {
        live: Live::NoOtherClosed,
        disk: Disk::History,
        ..state(0, 2, Bulk::Pause)
    };
    // (name, signals, state before, bound, state after)
    let cases: Vec<(&str, Signals, State, u64, State)> = vec![
        (
            "above the bound, calm",
            with(100, 5_000_001),
            at(400 * MB),
            WANTED_MAX,
            held(at(450 * MB)),
        ),
        (
            "at the bound",
            with(100, 5_000_000),
            at(400 * MB),
            WANTED_MAX,
            at(450 * MB),
        ),
        (
            "the staging state of #1783: credit 0",
            with(100, 5_274_600),
            held(state(0, 2, Bulk::Pause)),
            WANTED_MAX,
            held(at(50 * MB)),
        ),
        (
            "the start, above the bound",
            with(100, 5_274_600),
            State::START,
            WANTED_MAX,
            held(at(50 * MB)),
        ),
        (
            "above the bound at the cap",
            with(100, u64::MAX),
            held(at(MAX)),
            WANTED_MAX,
            held(at(MAX)),
        ),
        (
            "held, then under the bound",
            with(100, 4_999_999),
            held(at(400 * MB)),
            WANTED_MAX,
            at(450 * MB),
        ),
        (
            "above the bound in the dead band",
            with(200, 6_000_000),
            at(400 * MB),
            WANTED_MAX,
            held(at(400 * MB)),
        ),
        (
            "above the bound and hot by parts",
            with(301, 6_000_000),
            at(400 * MB),
            WANTED_MAX,
            held(at(200 * MB)),
        ),
        (
            "above the bound and P > 600",
            with(601, 6_000_000),
            at(400 * MB),
            WANTED_MAX,
            held(state(0, 2, Bulk::Pause)),
        ),
        (
            "above the bound past the history guard",
            Signals {
                disk_free: 299 * GB,
                ..with(100, 6_000_000)
            },
            at(400 * MB),
            WANTED_MAX,
            held(no_other),
        ),
        (
            "a lower bound, above it",
            with(100, 11),
            at(400 * MB),
            10,
            held(at(450 * MB)),
        ),
        (
            "a lower bound, at it",
            with(100, 10),
            held(at(400 * MB)),
            10,
            at(450 * MB),
        ),
    ];
    for (name, s, now, bound, want) in cases {
        assert_eq!(gov::decide(&s, &now, MAX, bound, &GUARDS), want, "{name}");
    }

    let reason =
        |s: Signals, now: State| step(&s, &now, false, MAX, WANTED_MAX, &GUARDS, false).reason;
    let up = reason(with(100, 5_000_001), at(400 * MB)).unwrap();
    assert!(
        up.contains("+5%") && up.contains("wanted 5000001 > 5000000: no new NIP-77 session"),
        "{up}"
    );
    assert_eq!(reason(with(100, 5_000_001), held(at(MAX))), None);
    let back = reason(with(200, 4_000_000), held(at(400 * MB))).unwrap();
    assert_eq!(back, "wanted 4000000 <= 5000000: NIP-77 sessions may start");
}

// Property: the caller doubles the epoch when the credit is 0 and P > 300 for two ticks in a row, up to 10 s; one
// such tick, or a second tick with P <= 300, does not double. Calm ticks halve the epoch back to 2 s before the
// credit rises.
// Source of truth: "The caller remembers the previous tick" and "Epoch return" of docs/spec/flow.md#governor.
#[test]
fn decide_epoch_rule() {
    let hot = sig(400, 0.95, 0.3);
    let zero = state(0, 2, Bulk::Pause);
    let first = step(&hot, &zero, false, MAX, WANTED_MAX, &GUARDS, false);
    assert_eq!((first.state.epoch, first.pressed), (EPOCH_MIN, true));
    let mut now = first.state;
    for want in [4, 8, 10, 10] {
        let s = step(&hot, &now, true, MAX, WANTED_MAX, &GUARDS, false);
        assert_eq!(s.state.epoch, Duration::from_secs(want));
        now = s.state;
    }
    // A pressed tick, then one at 300 parts: no doubling.
    let s = step(
        &sig(300, 0.95, 0.3),
        &zero,
        true,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!((s.state.epoch, s.pressed), (EPOCH_MIN, false));
    // Credit above 0 after the halving: not pressed.
    let s = step(
        &hot,
        &state(400 * MB, 2, Bulk::MayStart),
        true,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!((s.state.epoch, s.pressed), (EPOCH_MIN, false));
    // Back: 10 s, 5 s, 2.5 s, 2 s, then the credit.
    let calm = sig(100, 0.5, 0.1);
    let mut now = state(0, 10, Bulk::Pause);
    for want in [5_000, 2_500, 2_000] {
        now = step(&calm, &now, false, MAX, WANTED_MAX, &GUARDS, false).state;
        assert_eq!((now.epoch.as_millis(), now.credit), (want, 0));
    }
    now = step(&calm, &now, false, MAX, WANTED_MAX, &GUARDS, false).state;
    assert_eq!(now, state(50 * MB, 2, Bulk::MayStart));
}

// Property: the epoch is never below the chain floor: a tick at a shorter epoch raises it to the floor in every branch
// and names the floor in its reason; calm ticks halve a longer epoch only down to the floor, then the credit rises
// and bulk may start; the doubling of a pressed engine starts from the floor and stops at 10 s.
// Source of truth: "The epoch follows the chain" of docs/spec/flow.md#governor, applied by hand to each case.
#[test]
fn epoch_never_below_the_chain_floor() {
    let floor = |s: Signals, ms: u64| Signals {
        chain_floor: Duration::from_millis(ms),
        ..s
    };
    let calm = sig(100, 0.5, 0.1);
    // Calm at 2 s with a floor of 3 s: the epoch goes to 3 s and, at the floor, the credit rises in the same tick.
    let s = step(
        &floor(calm, 3_000),
        &state(0, 2, Bulk::Pause),
        false,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!(s.state, state(50 * MB, 3, Bulk::MayStart));
    let reason = s.reason.unwrap();
    assert!(reason.contains("chain floor 3.0 s"), "{reason}");
    // Calm at 10 s with a floor of 3 s: 5 s, then 3 s, then the credit.
    let mut now = state(0, 10, Bulk::Pause);
    for want in [5_000, 3_000] {
        now = step(
            &floor(calm, 3_000),
            &now,
            false,
            MAX,
            WANTED_MAX,
            &GUARDS,
            false,
        )
        .state;
        assert_eq!(
            (now.epoch.as_millis(), now.credit, now.bulk),
            (want, 0, Bulk::Pause)
        );
    }
    now = step(
        &floor(calm, 3_000),
        &now,
        false,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    )
    .state;
    assert_eq!(now, state(50 * MB, 3, Bulk::MayStart));
    // Dead band, hot, P > 600 and the collection guard: each raises the epoch to the floor and keeps its own rule.
    let raised =
        |s: Signals, now: State| gov::decide(&floor(s, 4_500), &now, MAX, WANTED_MAX, &GUARDS);
    assert_eq!(
        raised(sig(200, 0.5, 0.1), state(0, 2, Bulk::Pause))
            .epoch
            .as_millis(),
        4_500
    );
    let hot = raised(sig(320, 0.5, 0.1), state(400 * MB, 2, Bulk::MayStart));
    assert_eq!((hot.epoch.as_millis(), hot.credit), (4_500, 200 * MB));
    let stop = raised(sig(700, 0.5, 0.1), state(400 * MB, 2, Bulk::MayStart));
    assert_eq!(
        (stop.epoch.as_millis(), stop.credit, stop.bulk),
        (4_500, 0, Bulk::Pause)
    );
    let guard = Signals {
        disk_free: 200 * GB,
        ..sig(100, 0.5, 0.1)
    };
    let closed = raised(guard, state(400 * MB, 2, Bulk::MayStart));
    assert_eq!(
        (closed.epoch.as_millis(), closed.disk),
        (4_500, Disk::Collection)
    );
    // Pressed at the floor of 3 s: 6 s, then 10 s; a floor of 10 s holds 10 s.
    let pressed = floor(sig(400, 0.95, 0.3), 3_000);
    let first = step(
        &pressed,
        &state(0, 2, Bulk::Pause),
        false,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!(
        (first.state.epoch.as_millis(), first.pressed),
        (3_000, true)
    );
    let second = step(
        &pressed,
        &first.state,
        true,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!(second.state.epoch.as_millis(), 6_000);
    let third = step(
        &pressed,
        &second.state,
        true,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!(third.state.epoch.as_millis(), 10_000);
    let at_max = step(
        &floor(calm, 10_000),
        &state(0, 10, Bulk::Pause),
        false,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    );
    assert_eq!(at_max.state, state(50 * MB, 10, Bulk::MayStart));
}

/// The chain time of each epoch on the slow disk of the test of a slow chain, ms: 0.4 of a 2 s epoch, between the calm
/// 0.25 and the hot 0.5.
const SLOW_CHAIN_MS: u64 = 800;

// Property: on a disk where each chain takes a fixed 0.8 s, the epoch follows the chain and bulk work gets its
// go-ahead: the governor gets a chain time for each epoch of a real chain, after five of the same
// time, so that the first tick has its median and is no calm one; from the 20th it
// raises the epoch to 5 x the p95 chain time, 4 s, the chain opens its next epoch at that length, L falls to 0.2, under
// the calm 0.25, and a calm tick gives `may_start` (at the 16th tick on an engine that no other test loads). Before the
// chain floor, L stayed at 0.4 of the 2 s epoch: a dead band at every tick of 50, and bulk work never started. The
// chain times are given, not measured: the verdict does not hang on the speed of the engine. Source of truth: the
// deadlines that the chain asks of its clock, the `governor` row read by SQL, and docs/spec/flow.md#governor ("The
// epoch follows the chain", L, the calm 0.25), by hand: 5 x 800 ms.
#[tokio::test]
async fn slow_chain_lets_bulk_start() {
    /// 2026-12-10 00:00:00 UTC.
    const START_MS: i64 = 1_796_860_800_000;
    let db = TempDb::new().await;
    let url = bigbrotr_core::url::canonical("wss://slow.example.com").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let clock = Manual::new(START_MS);
    let (epoch_tx, epoch) = watch::channel(Duration::ZERO);
    let writer = db.writer().await.with_inputs(Inputs {
        epoch,
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    let (ended_tx, ended) = watch::channel(ChainTimes::default());
    let (_collect, collect) = watch::channel(serde_json::Value::Null);
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            max: MAX,
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended,
        writer.chain_running(),
        epoch_tx,
        collect,
        metrics::StoreMetrics::default(),
    );
    let (tx, rx) = mpsc::channel(4);
    let (acks_tx, mut acks) = watch::channel(None);
    let chain = tokio::spawn(chain::run(
        rx,
        writer,
        acks_tx,
        tokio::sync::mpsc::unbounded_channel().0,
    ));
    let mut deadline = clock.deadline();
    let mut tick_s = u64::try_from(START_MS / 1_000).unwrap();
    let mut lengths = Vec::new();
    let mut last_due = START_MS;
    let mut started = None;
    for _ in 0..5 {
        ended_tx.send_modify(|t| t.push(Duration::from_millis(SLOW_CHAIN_MS)));
    }
    for n in 1..=50_u64 {
        // One epoch with a final row.
        let row = bigbrotr_store::writer::SessionRow {
            id: bigbrotr_core::SessionId(n),
            relay,
            access: bigbrotr_core::Access::Anon,
            method: bigbrotr_store::writer::SessionMethod::Req,
            filter: "{}".to_owned(),
            t_from: 100,
            t_to: 200,
            started_ms: START_MS,
            ended_ms: START_MS + 1,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 1,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: false,
            status: bigbrotr_core::session::Status::Ok,
            compared: 0,
            missing_known: 0,
        };
        tx.send(chain::Item::Session(
            row,
            bigbrotr_store::writer::Stream::History,
            bigbrotr_store::writer::Change::Keep,
        ))
        .await
        .unwrap();
        // The chain takes the row into the open epoch before the clock seals it: the test runtime has one thread.
        while tx.capacity() < tx.max_capacity() {
            tokio::task::yield_now().await;
        }
        let due = *deadline
            .wait_for(|d| d.is_some_and(|d| d > last_due))
            .await
            .unwrap();
        let due = due.unwrap();
        lengths.push(due - last_due);
        last_due = due;
        clock.set(due);
        let number = u64::try_from(due).unwrap();
        acks.wait_for(|a| a.as_ref().is_some_and(|a| a.epoch == number))
            .await
            .unwrap();
        // As the writer publishes the time of a chain.
        ended_tx.send_modify(|t| t.push(Duration::from_millis(SLOW_CHAIN_MS)));
        tick_s += 10;
        let state = g.tick(db.store(), time(tick_s)).await.unwrap();
        if state.bulk == Bulk::MayStart {
            started = Some((n, state));
            break;
        }
    }
    drop(tx);
    let (n, state) =
        started.unwrap_or_else(|| panic!("no go-ahead in 50 epochs: epoch lengths {lengths:?} ms"));
    // The first epoch ran at 2 s; the governor raised the epoch to the chain floor, and the chain opened its next
    // epoch at that length. Other tests make the shared engine delay inserts (`DelayedInserts` counts for the whole
    // server), which the governor reads as pressure: then the epoch can be longer, and the go-ahead later.
    let floor = Duration::from_millis(5 * SLOW_CHAIN_MS);
    assert_eq!(lengths[0], 2_000, "{lengths:?}");
    assert!(state.epoch >= floor, "{state:?}");
    let next = deadline.borrow().unwrap() - last_due;
    assert!(
        u128::try_from(next).unwrap() >= floor.as_millis(),
        "the chain's next epoch: {next} ms"
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.bulk, Bulk::MayStart);
    assert!(r.l.unwrap() < 0.25, "L {:?} after {n} epochs", r.l);
    assert_eq!(
        i64::from(r.epoch_ms),
        i64::try_from(state.epoch.as_millis()).unwrap()
    );
    chain.abort();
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
        let s = step(
            &sig(p, m, l),
            &now,
            pressed,
            MAX,
            WANTED_MAX,
            &GUARDS,
            false,
        );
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

// Property: past the history guard live is `no_other_closed`, the credit 0 and bulk paused, whatever the parts; at the
// collection guard live is `closed` and bulk `stop`; a guard holds until free space is above it by the resume
// margin, and is then left in the give-up order (collection, then history, then none).
// Source of truth: the rule and the live and bulk states of docs/spec/flow.md#governor, the threshold table and
// the resume margin of docs/spec/flow.md#disk (180 GB: guards at 300 and 240 GB, margin 12 GB).
#[test]
fn no_other_closes_first() {
    let free = |gb: u64| Signals {
        disk_free: gb * GB,
        ..sig(100, 0.5, 0.1)
    };
    let full = state(MAX, 2, Bulk::MayStart);
    // (free GB, the guard before, the state after)
    let no_other = State {
        live: Live::NoOtherClosed,
        disk: Disk::History,
        ..state(0, 2, Bulk::Pause)
    };
    let closed = State {
        live: Live::Closed,
        disk: Disk::Collection,
        ..state(0, 2, Bulk::Stop)
    };
    let cases = [
        (299, full, no_other),
        (300, full, full),
        (311, no_other, no_other),
        (312, no_other, state(50 * MB, 2, Bulk::MayStart)),
        (239, no_other, closed),
        (239, full, closed),
        (251, closed, closed),
        (252, closed, no_other),
        (400, closed, state(50 * MB, 2, Bulk::MayStart)),
    ];
    for (gb, now, want) in cases {
        assert_eq!(
            gov::decide(&free(gb), &now, MAX, WANTED_MAX, &GUARDS),
            want,
            "{gb} GB free after {now:?}"
        );
    }
    // The guard comes first: 1,000 parts and a calm engine give the same disk states.
    let flood = Signals {
        parts: 1_000,
        ..free(239)
    };
    assert_eq!(gov::decide(&flood, &full, MAX, WANTED_MAX, &GUARDS), closed);
    let reason = step(&free(299), &full, false, MAX, WANTED_MAX, &GUARDS, false)
        .reason
        .unwrap();
    assert!(reason.contains("history guard"), "{reason}");
    let reason = step(
        &free(239),
        &no_other,
        false,
        MAX,
        WANTED_MAX,
        &GUARDS,
        false,
    )
    .reason
    .unwrap();
    assert!(reason.contains("collection guard"), "{reason}");
}

/// The chain time of a calm epoch: 0.1 of the 2 s epoch.
const CALM_CHAIN: Duration = Duration::from_millis(200);

/// The writer's side of a governor: the chain times, the chain in flight, the epoch length it reads; and the summary
/// that collect gives it.
struct Writer {
    ended: watch::Sender<ChainTimes>,
    running: watch::Sender<Option<SystemTime>>,
    epoch: watch::Receiver<Duration>,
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
        max: MAX,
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
    let (epoch_tx, epoch) = watch::channel(Duration::ZERO);
    let (collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let g = Governor::new(
        pool.credit(),
        limits,
        received,
        ended_rx,
        running_rx,
        epoch_tx,
        collect_rx,
        m,
    );
    let w = Writer {
        ended,
        running,
        epoch,
        collect,
    };
    (g, w)
}

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

/// Ticks from `t` on until the credit is above 0; the next tick time. No chain is in flight, so L is 0 unless the
/// caller sent chain times. The merge pool is shared with every other test on the engine: a busy moment can make one
/// tick a dead band, so the credit rises within a few ticks.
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
// reason; the epoch stays 2 s on the writer's channel; `bb_store_days_marked` counts the marked insert days.
// Source of truth: the number of insert blocks (one part each while merges stop), the credit law of
// docs/spec/flow.md#governor, the marks the test wrote, and for the free bytes of the row the disk `default` in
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
    assert_eq!(*w.epoch.borrow(), EPOCH_MIN);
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
    // Two days of `tags` and one of `id_index`; a second mark of a day adds no row.
    for (tbl, ins) in [
        (Locator::Tags, 20_796),
        (Locator::Tags, 20_797),
        (Locator::IdIndex, 20_796),
        (Locator::Tags, 20_796),
    ] {
        marked_day::mark(db.postgres(), tbl, ins, time(t))
            .await
            .unwrap();
    }
    run(&mut g, &db, &[t]).await;

    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.at, time(t));
    assert_eq!(r.l, Some(0.1));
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
    assert_eq!(*w.epoch.borrow(), EPOCH_MIN);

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
        "bb_store_days_marked",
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
    assert!(text.contains("bb_store_epoch_seconds 2.0\n"), "{text}");
    assert!(text.contains("bb_store_days_marked 3\n"), "{text}");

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
// takes an unread disk or `wanted` count of 0 as a fact.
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

// Property: the governor counts the `wanted` rows at each tick and, above the bound it was given, holds new NIP-77
// sessions in the state that collect reads, while its credit still rises from 0: before the rule of #1877 a count above
// the bound halved the credit at every tick, so it stayed 0 for good. At the bound sessions may start, above it they
// hold again, each change with its reason in the row; a tick that cannot read the engines holds them. The row carries
// the bound of the tick, and the tick of a job, which knows no PostgreSQL share, keeps that of the last collect.
// Source of truth: the `wanted` rows the test writes and deletes by SQL, the `governor` row by SQL, the bound the test
// sets (`with_wanted_max`, as collect sets the one of its share), docs/spec/flow.md#governor.
#[tokio::test]
async fn wanted_above_the_bound_holds_nip77() {
    let db = TempDb::new().await;
    let url = bigbrotr_core::url::canonical("wss://wanted.example.com").unwrap();
    let relay = i32::try_from(db.store().relay_id(&url, "operator").await.unwrap().0).unwrap();
    let id = |n: u8| [n; 32];
    let ids: Vec<[u8; 32]> = (0..11).map(id).collect();
    wanted::insert(db.postgres(), relay, UNIX_EPOCH, &ids)
        .await
        .unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (g, _w) = new_governor(&pool, metrics::StoreMetrics::default());
    let mut g = g.with_wanted_max(10);
    let t = raise_credit(&mut g, &pool, &db, 7_000).await;
    let held = tick(&mut g, &db, t).await;
    assert_eq!(held.neg, Neg::Hold);
    // From at least 5% of the cap, a hot tick of the shared engine halves it to 2.5% at the lowest: never to 0.
    assert!(held.credit > 0 && pool.credit().get() == held.credit);
    let bound = |r: &row::Governor| r.stages["store"]["wanted_max"].as_u64();
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.wanted, bound(&r)), (11, Some(10)));
    // No process holds the collect lock: the go-ahead of a job is a tick of its own.
    gov::go_ahead(db.store(), DiskFreeMin::Bytes(0)).await;
    let job = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(job.at > r.at);
    assert_eq!((job.wanted, bound(&job)), (11, Some(10)));

    let last = [wanted::Key { id: id(10), relay }];
    assert_eq!(wanted::delete_in(db.postgres(), &last).await.unwrap(), 1);
    assert_eq!(tick(&mut g, &db, t + 10).await.neg, Neg::MayStart);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(
        r.reason
            .contains("wanted 10 <= 10: NIP-77 sessions may start"),
        "{}",
        r.reason
    );
    wanted::insert(db.postgres(), relay, UNIX_EPOCH, &[id(10)])
        .await
        .unwrap();
    assert_eq!(tick(&mut g, &db, t + 20).await.neg, Neg::Hold);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(
        r.reason.contains("wanted 11 > 10: no new NIP-77 session"),
        "{}",
        r.reason
    );

    assert_eq!(wanted::delete_in(db.postgres(), &last).await.unwrap(), 1);
    assert_eq!(tick(&mut g, &db, t + 30).await.neg, Neg::MayStart);
    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();
    let unread = tick(&mut g, &db, t + 40).await;
    assert_eq!(unread.neg, Neg::Hold);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert!(r.reason.contains("engine read failed"), "{}", r.reason);
}

/// The scans of `wanted` and the rows of it that they gave, as PostgreSQL counts them in this database. The reads go
/// through the connection of the store, whose own counts are made visible first.
async fn wanted_reads(db: &TempDb) -> (i64, i64) {
    db.postgres()
        .execute("SELECT pg_stat_force_next_flush()", &[])
        .await
        .unwrap();
    let r = db
        .postgres()
        .query_one(
            "SELECT seq_scan + idx_scan, seq_tup_read + idx_tup_fetch FROM pg_stat_user_tables \
             WHERE relname = 'wanted'",
            &[],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

/// `n` relays of the registry of `db`.
async fn relays(db: &TempDb, n: usize) -> Vec<bigbrotr_core::RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = bigbrotr_core::url::canonical(&format!("wss://wanted{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// The id of number `n`, as `sha256(int4send(n))` in SQL.
fn wanted_id(n: i32) -> bigbrotr_core::EventId {
    use sha2::{Digest, Sha256};
    bigbrotr_core::EventId(Sha256::digest(n.to_be_bytes()).into())
}

// Property: with 20,000 `wanted` rows of 10 relays, a governor tick and `Store::wanted_count` of each relay scan
// `wanted` no time and read no row of it, and give the numbers of rows; only the first tick of a governor reads the
// table. At a bound of 20,000 NIP-77 sessions may start; a relay that announces the same ids again changes no
// count, and one new id takes the count above the bound, which holds them. Before #2151 each of these reads was a
// `count(*)` that scanned the whole table. Source of truth: the scan and row counters of PostgreSQL for the table
// (`pg_stat_user_tables`), and the numbers of rows that the test writes.
#[tokio::test]
async fn wanted_counts_read_no_row_of_the_table() {
    const ROWS: i32 = 20_000;
    let rows = u64::try_from(ROWS).unwrap();
    let db = TempDb::new().await;
    let r = relays(&db, 10).await;
    let keys: Vec<i32> = r.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) \
             SELECT sha256(int4send(n)), ($1::integer[])[n % 10 + 1], now() FROM generate_series(0, $2 - 1) AS n",
            &[&keys, &ROWS],
        )
        .await
        .unwrap();
    let pool = Pool::new(MB, MAX, MB);
    let (g, _w) = new_governor(&pool, metrics::StoreMetrics::default());
    let mut g = g.with_wanted_max(rows);
    let start = wanted_reads(&db).await;
    tick(&mut g, &db, 7_000).await;
    let before = wanted_reads(&db).await;
    assert!(before.0 > start.0, "the first tick reads the table");

    assert_eq!(tick(&mut g, &db, 7_010).await.neg, Neg::MayStart);
    let row = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(row.wanted, i64::from(ROWS));
    for relay in &r {
        assert_eq!(db.store().wanted_count(*relay).await.unwrap(), rows / 10);
    }
    assert_eq!(wanted_reads(&db).await, before, "a read of `wanted`");

    // Numbers 0, 10, 20, … are rows of the first relay.
    let again: Vec<_> = (0..1_000).map(|n| wanted_id(n * 10)).collect();
    let at = time(7_020);
    assert_eq!(db.store().want(r[0], at, &again).await.unwrap(), 0);
    assert_eq!(tick(&mut g, &db, 7_020).await.neg, Neg::MayStart);
    let one = [again[0], wanted_id(ROWS)];
    assert_eq!(db.store().want(r[0], at, &one).await.unwrap(), 1);
    assert_eq!(tick(&mut g, &db, 7_030).await.neg, Neg::Hold);
    assert_eq!(db.store().wanted_count(r[0]).await.unwrap(), rows / 10 + 1);
}

// Property: the counts of `wanted` that a governor tick and `Store::wanted_count` give are the committed rows: while
// another connection holds added and deleted rows in an open transaction, at the first tick and at a later one; after
// its commit; after its rollback; after the third failed fetch of an id; after the last row of a relay left; and after
// 100 transactions that ran beside 20 ticks, a third of them rolled back. A tick leaves at most one count per relay, so
// the counts do not grow. A new governor on the same database, a restart of collect, gives the same, also when the
// counts were loaded twice, as a restore leaves them. Source of truth: `count(*)` of the rows themselves, by SQL.
#[tokio::test]
async fn wanted_counts_are_the_committed_rows() {
    let db = TempDb::new().await;
    let r = relays(&db, 3).await;
    let ids = |range: std::ops::Range<i32>| range.map(wanted_id).collect::<Vec<_>>();
    let (other, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let insert = async |relay: usize, range: std::ops::Range<i32>| {
        let ids: Vec<[u8; 32]> = ids(range).iter().map(|id| id.0).collect();
        let relay = i32::try_from(r[relay].0).unwrap();
        wanted::insert(&other, relay, UNIX_EPOCH, &ids)
            .await
            .unwrap();
    };
    let delete = async |relay: usize, range: std::ops::Range<i32>| {
        let relay = i32::try_from(r[relay].0).unwrap();
        let keys: Vec<wanted::Key> = ids(range)
            .iter()
            .map(|id| wanted::Key { id: id.0, relay })
            .collect();
        wanted::delete_in(&other, &keys).await.unwrap();
    };
    let sql = async |text: &str| other.batch_execute(text).await.unwrap();
    // One tick, then its count and the count of each relay against the rows; returns the count.
    let check = async |g: &mut Governor, at: u64| {
        tick(g, &db, at).await;
        let one = async |text: &str| -> i64 {
            let row = db.postgres().query_one(text, &[]).await.unwrap();
            row.get(0)
        };
        let rows = one("SELECT count(*) FROM wanted").await;
        let row = row::read(db.postgres()).await.unwrap().unwrap();
        assert_eq!(row.wanted, rows, "at {at}");
        for relay in &r {
            let rows = one(&format!(
                "SELECT count(*) FROM wanted WHERE relay = {}",
                relay.0
            ))
            .await;
            let n = db.store().wanted_count(*relay).await.unwrap();
            assert_eq!(n, u64::try_from(rows).unwrap(), "{relay:?} at {at}");
        }
        let most = "SELECT coalesce(max(n), 0) FROM \
                    (SELECT count(*) AS n FROM wanted_count GROUP BY relay) AS c";
        assert!(one(most).await <= 1, "the counts grow at {at}");
        rows
    };

    let governor = || {
        let pool = Pool::new(MB, MAX, MB);
        new_governor(&pool, metrics::StoreMetrics::default())
    };
    let (mut g, _w) = governor();
    insert(0, 0..20).await;
    insert(1, 10..20).await;
    sql("BEGIN").await;
    insert(0, 20..25).await;
    delete(1, 10..13).await;
    assert_eq!(check(&mut g, 100).await, 30);
    sql("COMMIT").await;
    assert_eq!(check(&mut g, 110).await, 32);

    sql("BEGIN").await;
    insert(2, 0..7).await;
    delete(0, 0..25).await;
    assert_eq!(check(&mut g, 120).await, 32);
    sql("ROLLBACK").await;
    assert_eq!(check(&mut g, 130).await, 32);

    // Number 15 is a row of the first two relays: its third failure takes both.
    for _ in 0..wanted::ATTEMPTS {
        db.store().fetch_failed(&ids(15..16), &[]).await.unwrap();
    }
    assert_eq!(check(&mut g, 140).await, 30);
    delete(1, 10..20).await;
    assert_eq!(check(&mut g, 150).await, 24);

    let writes = async {
        for n in 0..100_i32 {
            sql("BEGIN").await;
            insert(2, 100 + n * 10..110 + n * 10).await;
            delete(2, 95 + n * 10..100 + n * 10).await;
            sql(if n % 3 == 0 { "ROLLBACK" } else { "COMMIT" }).await;
        }
    };
    let ticks = async {
        for n in 0..20 {
            tick(&mut g, &db, 200 + n * 10).await;
        }
    };
    tokio::join!(writes, ticks);
    let rows = check(&mut g, 500).await;
    assert!(rows > 24, "{rows}");

    let (mut g, _w) = governor();
    assert_eq!(check(&mut g, 510).await, rows);
    sql("INSERT INTO wanted_count SELECT * FROM wanted_count").await;
    let (mut g, _w) = governor();
    assert_eq!(check(&mut g, 520).await, rows);
}

// Property: one slow chain among quick ones holds nothing: the credit does not fall and bulk work goes on, also when it
// took 15 epochs; six slow chains halve the credit, and so does one chain in flight that is older than its epoch, by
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
        .send_replace(Some(time(t) - Duration::from_millis(600)));
    run(&mut g, &db, &[t]).await;
    assert_eq!(l_and_reason(&db).await.0, 0.15);
    // The same one, stuck: 11 s, then 21 s of a 2 s epoch, half of each.
    for (at, l) in [(t + 10, 2.65), (t + 20, 5.15)] {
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
    assert_eq!(l, 15.0, "{reason}");
    assert_eq!(pool.credit().get(), before / 2, "{reason}");
}

/// A governor of `pool` on the writer of `db`, whose chain has the clock `clock`; and that writer.
async fn fed_governor(
    db: &TempDb,
    pool: &Pool,
    clock: &Manual,
) -> (Governor, bigbrotr_store::writer::Writer) {
    let (epoch_tx, epoch) = watch::channel(Duration::ZERO);
    let writer = db.writer().await.with_inputs(Inputs {
        epoch,
        clock: Arc::new(clock.clone()),
        ..Inputs::default()
    });
    let limits = Limits {
        max: MAX,
        disk_free_min: DiskFreeMin::Bytes(0),
        transfer_per_month: 0,
    };
    let g = Governor::new(
        pool.credit(),
        limits,
        Received::default(),
        writer.chain_times(),
        writer.chain_running(),
        epoch_tx,
        watch::channel(serde_json::Value::Null).1,
        metrics::StoreMetrics::default(),
    );
    (g, writer)
}

// Property: a tick that comes late misses no chain: 8 epochs of a real chain end with no tick among them, and the next
// tick reads L from the median of the last 6, so it is no calm one by default; a tick after which no chain ended, with
// none in flight, reads 0. Source of truth: `chain_ms` of the `batch` rows, read by SQL, and docs/spec/flow.md#governor
// (L: the nearest rank, by hand the third of 6, over the epoch of 2 s).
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
    let chain = tokio::spawn(chain::run(
        rx,
        writer,
        acks_tx,
        tokio::sync::mpsc::unbounded_channel().0,
    ));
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
    let want = f64::from(last[2]) / 2_000.0;
    let got = f64::from(r.l.unwrap());
    assert!((got - want).abs() < 1e-6, "L {got}, want {want}: {last:?}");
    assert_eq!(r.epoch_ms, 2_000);

    tick(&mut g, &db, at + 10).await;
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.at, r.l), (time(at + 10), Some(0.0)));
    drop(tx);
    chain.await.unwrap().unwrap();
}

// Property: in a disk stall the chain of a real writer feeds the governor its age: while a second session holds
// `batch`, the epoch transaction waits, `Writer::chain_running` keeps the time of the take, and with the clock 3 s
// past it a tick reads L = 0.75, half that age over the 2 s epoch, and halves the credit; after the hold ends the value
// goes at the acknowledgement. Source of truth: the clock the test sets, the lock wait in `pg_locks`, the `governor`
// row read by SQL, and docs/spec/flow.md#governor ("only the age of the stuck chain shows it, at the first tick at
// which the chain is older than an epoch"; the hot threshold 0.5 and the credit law).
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
    let chain = tokio::spawn(chain::run(
        rx,
        writer,
        acks_tx,
        tokio::sync::mpsc::unbounded_channel().0,
    ));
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
    assert_eq!(due, START_MS + 2_000);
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

    let stalled = due + 3_000;
    clock.set(stalled);
    g.tick(db.store(), ms_time(stalled)).await.unwrap();
    assert_eq!(pool.credit().get(), before / 2);
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(r.l, Some(0.75), "half of 3 s in flight / the 2 s epoch");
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
// its own tick; EXIT v0.4 row 3) and the failing sequence of PR #1103's second review (6 ticks of `pause`, L = 5.0).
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

// Property: bulk work gets `may_start` only from a calm tick at the 2 s epoch. P > 600, a hot tick that takes the
// credit below 1% of the cap and the history guard give `pause`; a hot tick that leaves credit keeps the go-ahead (the
// import of the worked example runs through ticks 3 to 8); the collection guard gives `stop`, which holds only while
// that guard holds: after it a dead band or an epoch halving gives `pause`, not `stop` and not `may_start`.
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
    let going = state(400 * MB, 2, Bulk::MayStart);
    // (name, signals, state before, bulk after)
    let cases = [
        ("P > 600", sig(601, 0.5, 0.1), going, Bulk::Pause),
        (
            "hot below 1%",
            sig(400, 0.5, 0.1),
            state(19 * MB, 2, Bulk::MayStart),
            Bulk::Pause,
        ),
        (
            "hot with credit left",
            sig(400, 0.5, 0.1),
            going,
            Bulk::MayStart,
        ),
        ("history guard", on(calm, 299), going, Bulk::Pause),
        ("collection guard", on(calm, 239), going, Bulk::Stop),
        (
            "dead band keeps a pause",
            dead,
            state(0, 2, Bulk::Pause),
            Bulk::Pause,
        ),
        (
            "calm at a 4 s epoch",
            calm,
            state(0, 4, Bulk::Pause),
            Bulk::Pause,
        ),
        (
            "calm at the 2 s epoch",
            calm,
            state(0, 2, Bulk::Pause),
            Bulk::MayStart,
        ),
    ];
    for (name, s, now, want) in cases {
        assert_eq!(
            gov::decide(&s, &now, MAX, WANTED_MAX, &GUARDS).bulk,
            want,
            "{name}"
        );
    }
    // After the collection guard, 400 GB free: a dead band, an epoch halving, then a calm tick at 2 s.
    let closed = gov::decide(
        &on(calm, 239),
        &state(0, 4, Bulk::Pause),
        MAX,
        WANTED_MAX,
        &GUARDS,
    );
    assert_eq!((closed.bulk, closed.disk), (Bulk::Stop, Disk::Collection));
    let mut now = closed;
    for (s, want) in [
        (dead, Bulk::Pause),
        (calm, Bulk::Pause),
        (calm, Bulk::MayStart),
    ] {
        now = gov::decide(&on(s, 400), &now, MAX, WANTED_MAX, &GUARDS);
        assert_eq!(now.bulk, want, "{now:?}");
    }
    assert_eq!(now.epoch, EPOCH_MIN);
}

/// A row of the governor written at `at` with `bulk`.
fn row_at(at: SystemTime, bulk: Bulk) -> row::Governor {
    row::Governor {
        at,
        credit: 0,
        cap: 1,
        epoch_ms: 2_000,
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

/// `go_ahead` with no session on the collect lock, again until it gives `may_start`. The merge pool is shared with every
/// other test on the engine: a busy moment can make one tick a dead band, so a calm tick comes within a few.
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
/// history guard at 10/9) and under the collection guard (at 8/3 of it), with the `bulk` and the guard of each. The
/// margins are 11% of the free space of the test host, far above what the other tests write meanwhile.
fn under_guards(free: u64) -> [(DiskFreeMin, Bulk, Disk); 2] {
    [
        (DiskFreeMin::Bytes(free / 3 * 2), Bulk::Pause, Disk::History),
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
// it), cap and credit 0 (no history pool). Free disk under the history guard gives `pause`, under the collection guard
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
        row::upsert(db.postgres(), &row_at(SystemTime::now(), Bulk::MayStart))
            .await
            .unwrap();
        assert_eq!(gov::go_ahead(db.store(), min).await, bulk, "{min:?}");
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

/// The class of a merge pool use M in the rule: under the calm 0.7, up to the hot 0.9, above it.
fn merge_class(m: Option<f32>) -> Option<u8> {
    let m = f64::from(m?);
    Some(u8::from(m >= 0.7) + u8::from(m > 0.9))
}

// Property (differential): on the same engine state, the `bulk` of the tick without collect equals the `bulk` that
// collect's governor writes with live load 0 (its writer alive with no chain in flight, nothing received, a `collect`
// part sent), each from the state after a start: on calm engines (`may_start` at least once), under the history guard,
// under the collection guard and over the parts limit. Only the merge pool, shared with every test on the engine, can
// change between the two ticks; a pair whose rows read M in two classes of the rule (0.7, 0.9) is no same state, and
// the pair runs again.
// Source of truth: collect's governor itself (`Governor::new` with the history cap of a test and the same
// `disk_free_min`), on the engines that the tick without collect read; "the disk guards and the parts limit hold the
// same" of docs/spec/flow.md#governor.
#[tokio::test]
async fn go_ahead_alone_equals_collect_tick() {
    let db = TempDb::new().await;
    let free = free_space(&db).await;
    let mut cases = vec![(FREE, None)];
    cases.extend(under_guards(free).map(|(min, bulk, _)| (min, Some(bulk))));
    cases.push((FREE, Some(Bulk::Pause)));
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
                max: MAX,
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
            if merge_class(a.m).is_none() || merge_class(a.m) != merge_class(c.m) {
                continue;
            }
            assert_eq!(alone, c.bulk, "{min:?}: {a:?} against {c:?}");
            match want {
                Some(w) => assert_eq!(alone, w, "{min:?}"),
                // Calm engines: a dead band or a hot moment of the shared merge pool gives both `pause`.
                None if alone != Bulk::MayStart => continue,
                None => {}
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
    m.epoch_commit_limit_seconds.set(5.0);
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
            max: MAX,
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
    sized.tick(db.store(), time(DEC_13_NOON)).await.unwrap();
    assert_eq!(thresholds_of_row(&db).await, (high.into(), None));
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

// Property: a day whose history quota is used sets the credit to 0 whatever the engine says, and names the reason
// once; the rest of the state (bulk, the epoch rule) follows the rule as without it: two hot ticks at credit 0
// double the epoch.
// Source of truth: "When the day's quota runs out: credit 0 until 00:00 UTC" and "Live is never cut" of
// docs/spec/flow.md#transfer; the epoch rule of docs/spec/flow.md#governor.
#[test]
fn day_spent_cuts_the_credit() {
    let calm = sig(100, 0.5, 0.1);
    let going = state(400 * MB, 2, Bulk::MayStart);
    let first = step(&calm, &going, false, MAX, WANTED_MAX, &GUARDS, true);
    assert_eq!(first.state, state(0, 2, Bulk::MayStart));
    let reason = first.reason.unwrap();
    assert!(reason.contains("transfer_per_month"), "{reason}");
    assert!(!reason.contains("+5%"), "{reason}");
    let again = step(&calm, &first.state, false, MAX, WANTED_MAX, &GUARDS, true);
    assert_eq!((again.state, again.reason), (first.state, None));
    let hot = sig(400, 0.5, 0.1);
    let pressed = step(&hot, &going, false, MAX, WANTED_MAX, &GUARDS, true);
    assert!(pressed.pressed);
    let doubled = step(&hot, &pressed.state, true, MAX, WANTED_MAX, &GUARDS, true);
    assert_eq!(doubled.state.epoch, Duration::from_secs(4));
    let free = step(&calm, &first.state, false, MAX, WANTED_MAX, &GUARDS, false);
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

// Property: the governor counts the bytes the sockets received into the month of its row; when history used the day's
// quota the credit is 0 on the pool; a new governor on the same database (a restart) keeps the bytes used and the
// spent day; the next UTC day gives a new quota and the credit rises again. While the credit is 0 the row says since
// which tick of this governor, and it says nothing once the credit is above 0.
// Source of truth: the formula of docs/spec/flow.md#transfer worked by hand (cap 1.9 GB, 19 days left, no live
// yesterday: 100 MB a day); "The month's received bytes survive a restart" of issue #623.
#[tokio::test]
async fn transfer_survives_a_restart() {
    let db = TempDb::new().await;
    let pool = Pool::new(MB, MAX, MB);
    let cap = 1_900 * MB;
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
    ch.query("INSERT INTO events (kind, pubkey, created_at, id, level, ins) VALUES (1, repeat('a', 32), 1, repeat('b', 32), 'full', 1)")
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
        serde_json::json!({"tables_bytes": tables, "volume_bytes": volume, "disk_free_min_bytes": 0, "wanted_max": WANTED_MAX,
            "most_parts": {"table": "tags", "partition": "0"},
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
