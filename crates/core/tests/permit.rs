//! Property: the byte permits. Every byte taken returns; a pool never holds more than its size; history never takes from
//! live; while history waits its pool gives nothing, the others go on, and what it gave is read to its end; the permit
//! that a `Received` carries comes back whole once its copy is admitted, shrunk and dropped. Source of truth: a model of
//! the pools kept by the test (the bytes it asked for), not the numbers of `Pool`.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::task::{Context, Poll, Wake, Waker};

use bigbrotr_core::metrics::PermitMetrics;
use bigbrotr_core::permit::{NoPermit, Permit, Pool, PoolKind};
use bigbrotr_core::verify::{Check, admit};
use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId};
use common::{MAX_EVENT_SIZE, Signer};
use prometheus_client::registry::Registry;
use proptest::prelude::*;

const KINDS: [PoolKind; 5] = [
    PoolKind::Live,
    PoolKind::History,
    PoolKind::OldLive,
    PoolKind::OldHistory,
    PoolKind::Message,
];
const LIVE: u64 = 1_000;
const HISTORY_CAP: u64 = 2_000;
const OLD: u64 = 800;
const MESSAGE: u64 = 500;

/// The pools of the sizes above.
fn pools(metrics: &PermitMetrics) -> Pool {
    let pool = Pool::with_metrics(LIVE, HISTORY_CAP, MESSAGE, metrics);
    pool.resize(LIVE, HISTORY_CAP, OLD);
    pool
}

#[derive(Clone, Debug)]
enum Op {
    Take(usize, u64),
    Grow(usize, u64),
    Shrink(usize, u64),
    Split(usize, u64),
    Drop(usize),
    Goes(bool),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..KINDS.len(), 0..1_200u64).prop_map(|(k, b)| Op::Take(k, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Grow(i, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Shrink(i, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Split(i, b)),
        any::<usize>().prop_map(Op::Drop),
        any::<bool>().prop_map(Op::Goes),
    ]
}

/// The pools as the test sees them: what each held permit asked for, and whether history goes.
struct Model {
    held: Vec<(PoolKind, u64)>,
    goes: bool,
}

impl Model {
    fn used(&self, kind: PoolKind) -> u64 {
        self.held
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, b)| b)
            .sum()
    }

    /// A sum past `u64::MAX` never fits.
    fn fits(&self, kind: PoolKind, bytes: u64) -> bool {
        let size = match kind {
            PoolKind::Live => LIVE,
            PoolKind::History if !self.goes => return false,
            PoolKind::History => HISTORY_CAP,
            PoolKind::OldLive | PoolKind::OldHistory => OLD,
            PoolKind::Message => MESSAGE,
        };
        let all = self.used(kind).checked_add(bytes);
        all.is_some_and(|all| all <= size)
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn bytes_conserved(ops in proptest::collection::vec(op(), 0..200)) {
        let pool = pools(&PermitMetrics::default());
        let mut permits: Vec<Permit> = Vec::new();
        let mut model = Model { held: Vec::new(), goes: false };
        for op in ops {
            match op {
                Op::Take(k, bytes) => {
                    let kind = KINDS[k];
                    let expected = model.fits(kind, bytes);
                    let permit = pool.try_take(kind, bytes);
                    prop_assert_eq!(permit.is_some(), expected, "take {:?} {}", kind, bytes);
                    if let Some(permit) = permit {
                        permits.push(permit);
                        model.held.push((kind, bytes));
                    }
                }
                Op::Grow(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    let fits = model.fits(model.held[i].0, bytes);
                    prop_assert_eq!(permits[i].grow(bytes), fits);
                    model.held[i].1 += if fits { bytes } else { 0 };
                }
                Op::Shrink(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    permits[i].shrink_to(bytes);
                    model.held[i].1 = model.held[i].1.min(bytes);
                }
                Op::Split(i, bytes) if !permits.is_empty() => {
                    // A split moves bytes between two permits of one pool: it fits when the permit holds that many, also
                    // while history waits.
                    let i = i % permits.len();
                    let (kind, held) = model.held[i];
                    let part = permits[i].split(bytes);
                    prop_assert_eq!(part.is_some(), bytes <= held, "split {:?} {} of {}", kind, bytes, held);
                    if let Some(part) = part {
                        permits.push(part);
                        model.held[i].1 = held - bytes;
                        model.held.push((kind, bytes));
                    }
                }
                Op::Drop(i) if !permits.is_empty() => {
                    let i = i % permits.len();
                    drop(permits.swap_remove(i));
                    model.held.swap_remove(i);
                }
                Op::Goes(goes) => {
                    model.goes = goes;
                    pool.let_history(goes);
                    prop_assert_eq!(pool.history_goes(), goes);
                }
                Op::Grow(..) | Op::Shrink(..) | Op::Split(..) | Op::Drop(_) => {}
            }
            for kind in KINDS {
                prop_assert_eq!(pool.in_use(kind), model.used(kind), "{:?}", kind);
                prop_assert!(pool.in_use(kind) <= pool.size(kind), "{:?}", kind);
            }
            for (permit, (kind, bytes)) in permits.iter().zip(&model.held) {
                prop_assert_eq!((permit.kind(), permit.bytes()), (*kind, *bytes));
            }
        }
        drop(permits);
        for kind in KINDS {
            prop_assert_eq!(pool.in_use(kind), 0, "{:?}", kind);
        }
    }
}

/// A waker that counts its wakes.
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn counting_waker() -> (Arc<Count>, Waker) {
    let count = Arc::new(Count(AtomicUsize::new(0)));
    (count.clone(), Waker::from(count))
}

#[test]
fn live_never_lends_to_history() {
    let pool = Pool::new(100, 100, 100);
    pool.let_history(true);

    // History full: one byte more fails while live and the message pool are empty.
    let history = pool.try_take(PoolKind::History, 100).unwrap();
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(pool.in_use(PoolKind::Live), 0);
    drop(history);

    // Live full: history still has its whole pool, and live gets nothing from it.
    let live = pool.try_take(PoolKind::Live, 100).unwrap();
    assert!(pool.try_take(PoolKind::Live, 1).is_none());
    let history = pool.try_take(PoolKind::History, 100).unwrap();
    assert_eq!(pool.in_use(PoolKind::History), 100);

    // The message pool has its own size too.
    let message = pool.try_take(PoolKind::Message, 60).unwrap();
    assert!(pool.try_take(PoolKind::Message, 41).is_none());
    let message = (message, pool.try_take(PoolKind::Message, 40).unwrap());
    assert_eq!(pool.in_use(PoolKind::Message), 100);
    drop((live, history, message));
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0);
    }
}

/// Property: history waits at the start and whenever it is told to. Then a take of it ends at once and says why, as does one
/// that waited for room, while the other pools give as before; what it holds stays out. One larger than the pool ends too.
#[test]
fn history_that_waits_ends_each_take() {
    let pool = Pool::new(1_000, 1_000, 1_000);
    let (count, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    let wakes = || count.0.load(Ordering::SeqCst);
    let waits = |p| matches!(p, Poll::Ready(Err(NoPermit::HistoryWaits)));
    assert!(waits(pool.poll_take(PoolKind::History, 1, &mut cx)));
    let others = [PoolKind::Live, PoolKind::Message].map(|kind| pool.try_take(kind, 1_000));
    assert!(others.iter().all(Option::is_some));

    pool.let_history(true);
    let Poll::Ready(Ok(held)) = pool.poll_take(PoolKind::History, 1_000, &mut cx) else {
        panic!("the whole pool fits");
    };
    assert!(matches!(
        pool.poll_take(PoolKind::History, 1_001, &mut cx),
        Poll::Ready(Err(NoPermit::TooLarge))
    ));
    // Twice: a task waits once, and one change wakes it once.
    for _ in 0..2 {
        assert!(pool.poll_take(PoolKind::History, 1, &mut cx).is_pending());
    }
    drop(others);
    pool.let_history(true);
    assert_eq!(wakes(), 0, "live bytes and no change wake nobody");
    pool.let_history(false);
    assert_eq!(wakes(), 1);
    assert!(waits(pool.poll_take(PoolKind::History, 1, &mut cx)));
    assert_eq!(pool.in_use(PoolKind::History), 1_000);

    pool.let_history(true);
    assert!(pool.poll_take(PoolKind::History, 1, &mut cx).is_pending());
    drop(held);
    assert_eq!(wakes(), 2, "the bytes came back");
    assert!(pool.poll_take(PoolKind::History, 1, &mut cx).is_ready());
}

/// Property: pools that get smaller take no permit back and give nothing until what is in use fits; a waiter that can never
/// fit any more ends, and one that fits a larger pool gets its bytes; the gauges of the capacity follow.
#[test]
fn pools_take_a_new_size() {
    let mut registry = Registry::default();
    let metrics = bigbrotr_core::metrics::register(&mut registry);
    let pool = Pool::with_metrics(100, 200, 50, &metrics);
    pool.let_history(true);
    let live = pool.try_take(PoolKind::Live, 80).unwrap();
    let history = pool.try_take(PoolKind::History, 150).unwrap();
    let (wakes, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    for (kind, bytes) in [(PoolKind::Live, 60), (PoolKind::History, 120)] {
        assert!(pool.poll_take(kind, bytes, &mut cx).is_pending());
    }

    pool.resize(50, 100, 0);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 2);
    assert_eq!(pool.in_use(PoolKind::Live), 80);
    assert_eq!(pool.in_use(PoolKind::History), 150);
    for (kind, bytes) in [(PoolKind::Live, 60), (PoolKind::History, 120)] {
        assert!(matches!(
            pool.poll_take(kind, bytes, &mut cx),
            Poll::Ready(Err(NoPermit::TooLarge))
        ));
        assert!(pool.try_take(kind, 1).is_none());
    }
    let scraped = scrape(&registry);
    assert_eq!(capacity_of(&scraped, PoolKind::Live), Some(50));
    assert_eq!(capacity_of(&scraped, PoolKind::History), Some(100));
    assert_eq!(capacity_of(&scraped, PoolKind::Message), Some(50));
    drop((live, history));
    drop(pool.try_take(PoolKind::Live, 50).unwrap());

    pool.resize(300, 400, 0);
    drop(pool.try_take(PoolKind::History, 400).unwrap());
    drop(pool.try_take(PoolKind::Live, 300).unwrap());
}

/// A history request reserves its worst case, and each message of the answer is moved out of that reservation: an answer in
/// flight is read also when history waits, and when the pool is full.
#[test]
fn an_answer_in_flight_is_read_to_its_end() {
    let pool = Pool::new(1_000, 5_000, 1_000);
    pool.let_history(true);
    let mut reservation = pool.try_take(PoolKind::History, 5_000).unwrap();

    // A waiting history take is not woken by a split: no byte comes back.
    let (count, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(pool.poll_take(PoolKind::History, 1, &mut cx).is_pending());

    let check = reservation.split(1_200).unwrap();
    let page = reservation.split(3_800).unwrap();
    assert_eq!(
        (check.kind(), check.bytes()),
        (PoolKind::History, 1_200),
        "same pool"
    );
    assert_eq!(page.bytes(), 3_800);
    assert_eq!(reservation.bytes(), 0, "all 5,000 moved out");
    assert_eq!(
        pool.in_use(PoolKind::History),
        5_000,
        "the pool counts the same"
    );
    assert_eq!(count.0.load(Ordering::SeqCst), 0, "a split wakes no one");
    pool.let_history(false);

    // A message larger than what is left, or a size at the limit of u64: no part, the permit as it was.
    assert!(reservation.split(1).is_none());
    let mut page = page;
    assert!(page.split(3_801).is_none());
    assert!(page.split(u64::MAX).is_none());
    assert_eq!(page.bytes(), 3_800);
    assert_eq!(pool.in_use(PoolKind::History), 5_000);

    // A part is a permit of its own: kept after admission, then dropped, it gives its bytes back.
    let mut kept = page.split(3_800).unwrap();
    kept.shrink_to(900);
    assert_eq!(pool.in_use(PoolKind::History), 1_200 + 900);
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        1,
        "history that waits wakes the waiter"
    );
    drop((reservation, page, check, kept));
    assert_eq!(pool.in_use(PoolKind::History), 0);
    for kind in [PoolKind::Live, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// The parts of one reservation can be dropped on other threads (the copy travels to the writer task): the pool
/// ends at zero and never counts more than was taken. Source of truth: the size of the one take.
#[test]
fn split_parts_dropped_on_other_threads_return_every_byte() {
    let pool = Pool::new(0, 100_000, 0);
    pool.let_history(true);
    let mut reservation = pool.try_take(PoolKind::History, 100_000).unwrap();
    let parts: Vec<Permit> = (0..1_000)
        .map(|_| reservation.split(100).unwrap())
        .collect();
    assert_eq!(reservation.bytes(), 0);
    let mut parts = parts.into_iter();
    std::thread::scope(|s| {
        for _ in 0..8 {
            let chunk: Vec<Permit> = parts.by_ref().take(125).collect();
            let pool = &pool;
            s.spawn(move || {
                for part in chunk {
                    assert!(pool.in_use(PoolKind::History) <= 100_000);
                    drop(part);
                }
            });
        }
    });
    drop(reservation);
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// The bytes a known copy keeps after admission: id, relay, time, method (docs/spec/flow.md#permits, an estimate).
const KNOWN_ROW: u64 = 48;

fn copy(raw: &str, method: Method, permit: Permit) -> Received {
    Received {
        relay: RelayId(3),
        method,
        access: bigbrotr_core::Access::Anon,
        raw: raw.as_bytes().to_vec().into(),
        recv_ms: 1_765_000_000_000,
        permit,
    }
}

/// The path of docs/spec/flow.md#permits, rules 1 to 3: a live copy takes its received size before parsing; a
/// history copy splits its size off the request reservation; after admission the permit shrinks to the kept row (the
/// whole row for a new body, 48 B for a known copy); a rejected copy gives everything back when it drops. Once every
/// copy and the reservation drop, every pool is at zero.
#[test]
fn admitted_copy_permit_returns_every_pool_to_zero() {
    let pool = Pool::new(100_000, 100_000, 10_000);
    pool.let_history(true);
    let policy = KindPolicy::all(Level::Full);
    let signer = Signer::new(9);
    let raw = signer.sign(
        1_765_000_000,
        1,
        &[vec!["t".into(), "nostr".into()]],
        "hello",
    );
    let len = u64::try_from(raw.len()).unwrap();

    // Live, a new id: the full check, then the permit keeps the whole row until its epoch is confirmed.
    let live = copy(
        &raw,
        Method::Live,
        pool.try_take(PoolKind::Live, len).unwrap(),
    );
    assert_eq!(
        pool.in_use(PoolKind::Live),
        len,
        "the received size, before parsing"
    );
    let admitted = admit(&live, &policy, MAX_EVENT_SIZE, |_| None).unwrap();
    assert_eq!(admitted.check(), Check::Full);
    let row = u64::try_from(admitted.event().canonical_size()).unwrap();
    let mut new_body = live.permit;
    new_body.shrink_to(row);
    assert_eq!(pool.in_use(PoolKind::Live), row);

    // History: one reservation for the page; each message splits its own bytes off it.
    let mut reservation = pool.try_take(PoolKind::History, 2_500).unwrap();
    let known = copy(&raw, Method::Req, reservation.split(len).unwrap());
    assert_eq!(reservation.bytes(), 2_500 - len);
    assert_eq!(
        pool.in_use(PoolKind::History),
        2_500,
        "a split takes nothing more"
    );
    let fingerprint = admitted.fingerprint();
    let again = admit(&known, &policy, MAX_EVENT_SIZE, |_| Some(fingerprint)).unwrap();
    assert_eq!(again.check(), Check::Fingerprint);
    let mut known_row = known.permit;
    known_row.shrink_to(KNOWN_ROW);
    assert_eq!(pool.in_use(PoolKind::History), 2_500 - len + KNOWN_ROW);

    // An answer larger than what is left: no split, and it takes a permit of its whole size.
    let left = reservation.bytes();
    assert!(reservation.split(left + 1).is_none());
    assert_eq!(reservation.bytes(), left, "a failed split changes nothing");
    let bad = copy(
        &raw.replacen("hello", "hellO", 1),
        Method::Req,
        pool.try_take(PoolKind::History, left + 1).unwrap(),
    );
    assert!(admit(&bad, &policy, MAX_EVENT_SIZE, |_| None).is_err());
    drop(bad);
    assert_eq!(
        pool.in_use(PoolKind::History),
        left + KNOWN_ROW,
        "a rejected copy gives all its bytes back"
    );

    // The epoch is acknowledged: the kept rows drop, and the reservation with them.
    drop((new_body, known_row, reservation));
    for kind in KINDS {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Hostile frames: a cut event, an event over `max_event_size`, and a size that no reservation holds. The permit is
/// the size of the bytes that arrived, never a size that the frame claims; a rejected copy gives exactly that back,
/// once. Source of truth: the length of each frame, and a guard permit that a second give-back would eat into.
#[test]
fn hostile_frame_permit_is_its_received_size_and_comes_back_once() {
    let pool = Pool::new(4 * 1024 * 1024, 4 * 1024 * 1024, 0);
    pool.let_history(true);
    let guard = pool.try_take(PoolKind::Live, 7).unwrap();
    let policy = KindPolicy::all(Level::Full);
    let whole = Signer::new(4).sign(1_765_000_000, 1, &[], "a long text that the cut leaves out");
    let cut = &whole[..whole.len() / 2];
    let big = Signer::new(4).sign(
        1_765_000_000,
        1,
        &[],
        &"x".repeat(usize::try_from(MAX_EVENT_SIZE).unwrap()),
    );
    for raw in [cut, big.as_str()] {
        let len = u64::try_from(raw.len()).unwrap();
        let r = copy(
            raw,
            Method::Live,
            pool.try_take(PoolKind::Live, len).unwrap(),
        );
        assert_eq!(r.permit.bytes(), len, "the received size");
        assert!(admit(&r, &policy, MAX_EVENT_SIZE, |_| None).is_err());
        drop(r);
        assert_eq!(
            pool.in_use(PoolKind::Live),
            7,
            "given back once, the guard intact"
        );
    }

    // A history message that claims more than the reservation holds, up to u64::MAX: no part, nothing moves.
    let mut reservation = pool.try_take(PoolKind::History, 1_000).unwrap();
    for claim in [1_001, u64::MAX] {
        assert!(reservation.split(claim).is_none());
    }
    assert_eq!(reservation.bytes(), 1_000);
    assert_eq!(pool.in_use(PoolKind::History), 1_000);
    drop((reservation, guard));
    for kind in KINDS {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// Every way a `Received` ends gives its bytes back exactly once: dropped whole, its permit moved out beside the
/// admitted copy (as an actor reports it) and dropped on another thread, held by a future that is cancelled while
/// pending, and dropped by many threads at once. Source of truth: the bytes taken, counted by the test, and a guard
/// permit that a second give-back would eat into (`give_back` saturates, so only the guard shows it).
#[test]
fn received_permit_comes_back_once_on_every_path() {
    let pool = Pool::new(1_000_000, 0, 0);
    let guard = pool.try_take(PoolKind::Live, 100).unwrap();
    let raw = Signer::new(5).sign(1_765_000_000, 1, &[], "race");
    let len = u64::try_from(raw.len()).unwrap();
    let take = || {
        copy(
            &raw,
            Method::Live,
            pool.try_take(PoolKind::Live, len).unwrap(),
        )
    };

    drop(take());
    assert_eq!(pool.in_use(PoolKind::Live), 100);

    // The permit leaves the `Received` and travels on; the rest of the `Received` drops first.
    let r = take();
    let admitted = admit(&r, &KindPolicy::all(Level::Full), MAX_EVENT_SIZE, |_| None).unwrap();
    let permit = r.permit;
    assert_eq!(
        pool.in_use(PoolKind::Live),
        100 + len,
        "a partial move frees nothing"
    );
    std::thread::spawn(move || drop((admitted, permit)))
        .join()
        .unwrap();
    assert_eq!(pool.in_use(PoolKind::Live), 100);

    // A cancel: the future that owns the copy is dropped while it waits.
    let r = take();
    let mut waiting = Box::pin(async move {
        std::future::pending::<()>().await;
        drop(r);
    });
    let mut cx = Context::from_waker(Waker::noop());
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    assert_eq!(pool.in_use(PoolKind::Live), 100 + len);
    drop(waiting);
    assert_eq!(pool.in_use(PoolKind::Live), 100);

    // Many copies dropped at once on eight threads.
    let copies: Vec<Received> = (0..800).map(|_| take()).collect();
    assert_eq!(pool.in_use(PoolKind::Live), 100 + 800 * len);
    let mut copies = copies.into_iter();
    std::thread::scope(|s| {
        for _ in 0..8 {
            let chunk: Vec<Received> = copies.by_ref().take(100).collect();
            s.spawn(move || drop(chunk));
        }
    });
    assert_eq!(pool.in_use(PoolKind::Live), 100);
    drop(guard);
    assert_eq!(pool.in_use(PoolKind::Live), 0);
}

/// No room left: the live pool holds one message, so no second `Received` can be built until the first drops (the
/// actor does not read its socket); while history waits a new take of it fails, a split of the held reservation still
/// works, and an empty reservation gives no part. Source of truth: the pool sizes set here.
#[test]
fn no_room_left_builds_no_received() {
    let raw = Signer::new(6).sign(1_765_000_000, 1, &[], "full");
    let len = u64::try_from(raw.len()).unwrap();
    let pool = Pool::new(len, 10 * len, 0);
    let first = copy(
        &raw,
        Method::Live,
        pool.try_take(PoolKind::Live, len).unwrap(),
    );
    assert!(
        pool.try_take(PoolKind::Live, 1).is_none(),
        "the live pool is full"
    );
    drop(first);
    let second = copy(
        &raw,
        Method::Live,
        pool.try_take(PoolKind::Live, len).unwrap(),
    );

    pool.let_history(true);
    let mut reservation = pool.try_take(PoolKind::History, len).unwrap();
    pool.let_history(false);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    let history = copy(&raw, Method::Req, reservation.split(len).unwrap());
    assert_eq!(reservation.bytes(), 0);
    assert!(reservation.split(1).is_none(), "nothing left to split");
    assert_eq!(pool.in_use(PoolKind::History), len);
    drop((second, history, reservation));
    for kind in KINDS {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// The value of each `bb_permits_*` sample in the text of `registry`, by its name with labels, as a scrape
/// reads it: signed and wide, so a value below 0 would show. A value that is not an integer fails the test.
fn scrape(registry: &Registry) -> HashMap<String, i128> {
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, registry).unwrap();
    text.lines()
        .filter(|l| l.starts_with("bb_permits_"))
        .map(|l| {
            let (name, value) = l.rsplit_once(' ').unwrap();
            (name.to_owned(), value.parse().unwrap())
        })
        .collect()
}

fn word(kind: PoolKind) -> &'static str {
    match kind {
        PoolKind::Live => "live",
        PoolKind::History => "history",
        PoolKind::OldLive => "old_live",
        PoolKind::OldHistory => "old_history",
        PoolKind::Message => "message",
    }
}

fn bytes_of(scraped: &HashMap<String, i128>, kind: PoolKind) -> Option<i128> {
    scraped
        .get(&format!("bb_permits_bytes{{pool=\"{}\"}}", word(kind)))
        .copied()
}

fn capacity_of(scraped: &HashMap<String, i128>, kind: PoolKind) -> Option<i128> {
    scraped
        .get(&format!(
            "bb_permits_capacity_bytes{{pool=\"{}\"}}",
            word(kind)
        ))
        .copied()
}

/// The ops of `op()`, and takes far over every pool, up to `u64::MAX`.
fn gauge_op() -> impl Strategy<Value = Op> {
    let huge = prop_oneof![Just(u64::MAX), 1_001..u64::MAX];
    prop_oneof![
        4 => op(),
        1 => (0..KINDS.len(), huge).prop_map(|(k, b)| Op::Take(k, b)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    // Property: after each take (by `try_take` or by `poll_take`, which never registers a byte for a waiting take),
    // shrink, split, drop and change of history, the text of the registry has `bb_permits_bytes{pool}`
    // equal to the bytes of the permits the test holds of that pool, and the capacity equal to the size given to the
    // pool; a take larger than a pool, up to `u64::MAX`, changes no gauge; after
    // the last drop each pool reads 0.
    // Source of truth: the ledger of the test (the bytes of each permit it holds) and the constructor sizes, never
    // the numbers of `Pool`; the OpenMetrics text that a scrape gets.
    #[test]
    fn gauges_follow_the_pools(ops in proptest::collection::vec(gauge_op(), 0..200)) {
        let mut registry = Registry::default();
        let metrics = bigbrotr_core::metrics::register(&mut registry);
        let pool = pools(&metrics);
        let mut permits: Vec<Permit> = Vec::new();
        let mut model = Model { held: Vec::new(), goes: false };
        for op in ops {
            match op {
                Op::Take(k, bytes) => {
                    let kind = KINDS[k];
                    let expected = model.fits(kind, bytes);
                    let permit = if bytes % 2 == 0 {
                        pool.try_take(kind, bytes)
                    } else {
                        match pool.poll_take(kind, bytes, &mut Context::from_waker(Waker::noop())) {
                            Poll::Ready(permit) => permit.ok(),
                            Poll::Pending => None,
                        }
                    };
                    prop_assert_eq!(permit.is_some(), expected, "take {:?} {}", kind, bytes);
                    if let Some(permit) = permit {
                        permits.push(permit);
                        model.held.push((kind, bytes));
                    }
                }
                Op::Grow(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    let fits = model.fits(model.held[i].0, bytes);
                    prop_assert_eq!(permits[i].grow(bytes), fits);
                    model.held[i].1 += if fits { bytes } else { 0 };
                }
                Op::Shrink(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    permits[i].shrink_to(bytes);
                    model.held[i].1 = model.held[i].1.min(bytes);
                }
                Op::Split(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    let (kind, held) = model.held[i];
                    if let Some(part) = permits[i].split(bytes) {
                        permits.push(part);
                        model.held[i].1 = held - bytes;
                        model.held.push((kind, bytes));
                    }
                }
                Op::Drop(i) if !permits.is_empty() => {
                    let i = i % permits.len();
                    drop(permits.swap_remove(i));
                    model.held.swap_remove(i);
                }
                Op::Goes(goes) => {
                    model.goes = goes;
                    pool.let_history(goes);
                }
                Op::Grow(..) | Op::Shrink(..) | Op::Split(..) | Op::Drop(_) => {}
            }
            let scraped = scrape(&registry);
            prop_assert_eq!(scraped.len(), 2 * KINDS.len());
            for (kind, size) in KINDS.into_iter().zip([LIVE, HISTORY_CAP, OLD, OLD, MESSAGE]) {
                prop_assert_eq!(bytes_of(&scraped, kind), Some(i128::from(model.used(kind))), "{:?}", kind);
                prop_assert_eq!(capacity_of(&scraped, kind), Some(i128::from(size)), "{:?}", kind);
            }
        }
        drop(permits);
        let scraped = scrape(&registry);
        for kind in KINDS {
            prop_assert_eq!(bytes_of(&scraped, kind), Some(0), "{:?}", kind);
        }
    }
}

/// A small generator of the steps of one thread, seeded by the thread: the same steps in every run.
struct Steps(u64);

impl Steps {
    fn below(&mut self, n: u64) -> u64 {
        // xorshift64
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// An index below `len`; 0 when `len` is 0.
    fn index(&mut self, len: usize) -> usize {
        let len = u64::try_from(len.max(1)).unwrap();
        usize::try_from(self.below(len)).unwrap()
    }
}

/// A future that takes `bytes` and then waits for the whole pool, which it cannot get while it holds a byte: polled
/// once and dropped, it is a task cancelled while it holds a permit (or, with no room, while it waits).
async fn hold_then_wait(pool: &Pool, bytes: u64, size: u64) -> (Option<Permit>, Option<Permit>) {
    let held = std::future::poll_fn(|cx| pool.poll_take(PoolKind::Live, bytes, cx))
        .await
        .ok();
    let all = std::future::poll_fn(|cx| pool.poll_take(PoolKind::Live, size, cx))
        .await
        .ok();
    (held, all)
}

// Property: 8 threads take, shrink, split and drop permits of one pool at once, and cancel tasks that wait for
// a permit or hold one (a future polled once and dropped); a scraper thread reads the registry the whole time. No
// scrape reads a value above the size or below 0; at each quiescent point (every thread at a barrier) the gauge
// equals the bytes the threads hold by their own ledgers, and `Pool::in_use`; at the end each gauge of the pools
// equals `Pool::in_use`, which is 0. A cancel path that gave bytes back without the gauge fails the quiescent check.
// A panic in the pool (a step of a worker, or a check of the main thread) fails the test and does not hang it.
// Source of truth: the ledger of each thread (the bytes of the permits in its hands), the pool size set here; the
// OpenMetrics text that a scrape gets.
#[test]
fn gauges_under_concurrent_drops() {
    const SIZE: u64 = 10_000;
    const THREADS: usize = 8;
    const ROUNDS: usize = 50;
    const STEPS: usize = 200;
    let mut registry = Registry::default();
    let metrics = bigbrotr_core::metrics::register(&mut registry);
    let pool = Pool::with_metrics(SIZE, SIZE, SIZE, &metrics);
    pool.resize(SIZE, SIZE, SIZE);
    let held: Vec<AtomicU64> = (0..THREADS).map(|_| AtomicU64::new(0)).collect();
    let quiet = Barrier::new(THREADS + 1);
    let stop = AtomicBool::new(false);
    let scrapes = AtomicUsize::new(0);
    // A failure is counted, never asserted inside the run, and a panic inside the run is caught and counted: a thread
    // that panics leaves the barrier, so the others would wait there for ever. A thread that panicked still meets every
    // barrier.
    let (out_of_range, ready_tasks) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let panics = AtomicUsize::new(0);
    let mut mismatches = Vec::new();
    std::thread::scope(|s| {
        let scraper = s.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                let scraped = scrape(&registry);
                let bytes = bytes_of(&scraped, PoolKind::Live);
                if !bytes.is_some_and(|b| (0..=i128::from(SIZE)).contains(&b)) {
                    out_of_range.fetch_add(1, Ordering::SeqCst);
                }
                scrapes.fetch_add(1, Ordering::SeqCst);
            }
        });
        // The run starts after the first scrape, so scrapes fall inside it.
        while scrapes.load(Ordering::SeqCst) == 0 && !scraper.is_finished() {
            std::thread::yield_now();
        }
        let mut workers = Vec::new();
        for (t, held) in held.iter().enumerate() {
            let (pool, quiet, ready_tasks, panics) = (&pool, &quiet, &ready_tasks, &panics);
            workers.push(s.spawn(move || {
                let mut steps = Steps(0x9E37_79B9_7F4A_7C15 ^ (u64::try_from(t).unwrap() + 1));
                let mut permits: Vec<Permit> = Vec::new();
                let mut panicked = false;
                for _ in 0..ROUNDS {
                    let round = || {
                        for _ in 0..STEPS {
                            let i = steps.index(permits.len());
                            match steps.below(7) {
                                0 | 1 => permits
                                    .extend(pool.try_take(PoolKind::Live, 1 + steps.below(400))),
                                2 if !permits.is_empty() => {
                                    let bytes = steps.below(permits[i].bytes() + 1);
                                    let part = permits[i].split(bytes);
                                    permits.extend(part);
                                }
                                3 if !permits.is_empty() => {
                                    let bytes = steps.below(permits[i].bytes() + 1);
                                    permits[i].shrink_to(bytes);
                                }
                                4 | 5 if !permits.is_empty() => drop(permits.swap_remove(i)),
                                _ => {
                                    let mut task =
                                        pin!(hold_then_wait(pool, 1 + steps.below(400), SIZE));
                                    let polled =
                                        task.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                                    if polled.is_ready() {
                                        ready_tasks.fetch_add(1, Ordering::SeqCst);
                                    }
                                }
                            }
                        }
                    };
                    if !panicked && catch_unwind(AssertUnwindSafe(round)).is_err() {
                        panicked = true;
                        panics.fetch_add(1, Ordering::SeqCst);
                    }
                    held.store(permits.iter().map(Permit::bytes).sum(), Ordering::SeqCst);
                    quiet.wait();
                    quiet.wait();
                }
                drop(permits);
            }));
        }
        for _ in 0..ROUNDS {
            quiet.wait();
            let ledger: u64 = held.iter().map(|h| h.load(Ordering::SeqCst)).sum();
            let read = || {
                (
                    bytes_of(&scrape(&registry), PoolKind::Live),
                    pool.in_use(PoolKind::Live),
                )
            };
            match catch_unwind(AssertUnwindSafe(read)) {
                Ok((gauge, in_use)) if gauge == Some(i128::from(ledger)) && in_use == ledger => {}
                Ok((gauge, in_use)) => mismatches.push((ledger, gauge, in_use)),
                Err(_) => {
                    panics.fetch_add(1, Ordering::SeqCst);
                }
            }
            quiet.wait();
        }
        // The scraper stops before a join can panic: else the scope would wait for it for ever.
        let joined: Vec<_> = workers.into_iter().map(|w| w.join()).collect();
        stop.store(true, Ordering::SeqCst);
        scraper.join().unwrap();
        for worker in joined {
            worker.unwrap();
        }
    });
    assert_eq!(panics.load(Ordering::SeqCst), 0, "panics inside the run");
    assert_eq!(
        mismatches,
        [],
        "(ledger, gauge, in_use) at quiescent points"
    );
    assert!(scrapes.load(Ordering::SeqCst) > 0);
    assert_eq!(
        out_of_range.load(Ordering::SeqCst),
        0,
        "scrapes out of 0..=size"
    );
    assert_eq!(
        ready_tasks.load(Ordering::SeqCst),
        0,
        "a task got the whole pool while it held a byte"
    );
    let scraped = scrape(&registry);
    for kind in KINDS {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
        assert_eq!(
            bytes_of(&scraped, kind),
            Some(i128::from(pool.in_use(kind))),
            "{kind:?}"
        );
        assert_eq!(
            capacity_of(&scraped, kind),
            Some(i128::from(SIZE)),
            "{kind:?}"
        );
    }
}
