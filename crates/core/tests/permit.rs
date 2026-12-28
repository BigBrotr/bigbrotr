//! Property: the byte permits of docs/spec/flow.md#permits. Every byte taken returns; a pool never holds more than
//! its size (history: more than the credit at the time of a take); history never takes from live; a credit of 0
//! blocks history only, and a change of the credit wakes a waiting history take; a split moves bytes inside one pool at any credit;
//! the permit that a `Received` carries comes back whole once its copy is admitted, shrunk and dropped.
//! Source of truth: a model of the pools kept by the test (the bytes it asked for), not the numbers of `Pool`.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::task::{Context, Poll, Wake, Waker};

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::verify::{Check, admit};
use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId};
use common::{MAX_EVENT_SIZE, Signer};
use prometheus_client::registry::Registry;
use proptest::prelude::*;

const KINDS: [PoolKind; 3] = [PoolKind::Live, PoolKind::History, PoolKind::Message];
const LIVE: u64 = 1_000;
const HISTORY_CAP: u64 = 2_000;
const MESSAGE: u64 = 500;

#[derive(Clone, Debug)]
enum Op {
    Take(usize, u64),
    Shrink(usize, u64),
    Split(usize, u64),
    Drop(usize),
    Credit(u64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3usize, 0..1_200u64).prop_map(|(k, b)| Op::Take(k, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Shrink(i, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Split(i, b)),
        any::<usize>().prop_map(Op::Drop),
        (0..3_000u64).prop_map(Op::Credit),
    ]
}

/// The permits of the spot checks at credit 0 (docs/spec/collect.md#spot-checks) stay inside the history cap, which the
/// memory of collect counts whole: 400 walks that stop at once, each with a permit of 50 kB for its check, get what the
/// pages in flight leave of the cap and not a byte more, and live and the message pool lose nothing. No other take gets
/// room by it. Source of truth: the sums of the test.
#[test]
fn checks_past_the_credit_stay_inside_the_cap() {
    const CAP: u64 = 60_000_000;
    const CHECK: u64 = 50_000;
    let pool = Pool::new(LIVE, CAP, MESSAGE);
    pool.credit().set(CAP);
    let pages = pool.try_take(PoolKind::History, 45_020_000).unwrap();
    pool.credit().set(0);
    let checks: Vec<Permit> = (0..400)
        .map_while(|_| pool.try_take_past_credit(CHECK))
        .collect();
    assert_eq!(checks.len(), 299, "(60,000,000 - 45,020,000) / 50,000");
    assert_eq!(pool.in_use(PoolKind::History), pages.bytes() + 299 * CHECK);
    assert!(pool.try_take(PoolKind::History, 1).is_none(), "no credit");
    assert!(pool.try_take_past_credit(CAP).is_none());
    assert!(pool.try_take_past_credit(u64::MAX).is_none());
    assert_eq!(pool.in_use(PoolKind::Live), 0);
    assert!(pool.try_take(PoolKind::Live, LIVE).is_some());
    drop(pages);
    let more = pool.try_take_past_credit(CHECK);
    assert_eq!(more.map(|p| p.bytes()), Some(CHECK), "the room came back");
    drop(checks);
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// The pools as the test sees them: what each held permit asked for, and the credit last set.
struct Model {
    held: Vec<(PoolKind, u64)>,
    credit: u64,
}

impl Model {
    fn used(&self, kind: PoolKind) -> u64 {
        self.held
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, b)| b)
            .sum()
    }

    fn limit(&self, kind: PoolKind) -> u64 {
        match kind {
            PoolKind::Live => LIVE,
            PoolKind::History => self.credit,
            PoolKind::Message => MESSAGE,
        }
    }

    fn fits(&self, kind: PoolKind, bytes: u64) -> bool {
        self.used(kind) + bytes <= self.limit(kind)
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn bytes_conserved(ops in proptest::collection::vec(op(), 0..200)) {
        let pool = Pool::new(LIVE, HISTORY_CAP, MESSAGE);
        let credit = pool.credit();
        let mut permits: Vec<Permit> = Vec::new();
        let mut model = Model { held: Vec::new(), credit: 0 };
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
                Op::Shrink(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    permits[i].shrink_to(bytes);
                    model.held[i].1 = model.held[i].1.min(bytes);
                }
                Op::Split(i, bytes) if !permits.is_empty() => {
                    // A split moves bytes between two permits of one pool: it fits whatever the credit, when the
                    // permit holds that many.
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
                Op::Credit(bytes) => {
                    model.credit = bytes.min(HISTORY_CAP);
                    prop_assert_eq!(credit.set(bytes), model.credit);
                }
                Op::Shrink(..) | Op::Split(..) | Op::Drop(_) => {}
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
    pool.credit().set(100);

    // History full: one byte more fails while live and the message pool are empty.
    let history = pool.try_take(PoolKind::History, 100).unwrap();
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(pool.in_use(PoolKind::Live), 0);
    drop(history);

    // Live full: history still has its whole credit, and live gets nothing from it.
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

#[test]
fn credit_zero_blocks_history_only() {
    let pool = Pool::new(1_000, 1_000, 1_000);
    let credit = pool.credit();
    assert_eq!(credit.get(), 0, "the credit starts at 0");

    // At credit 0 a history take fails while a live take of the same size succeeds.
    assert!(pool.try_take(PoolKind::History, 300).is_none());
    let live = pool.try_take(PoolKind::Live, 300).unwrap();
    let message = pool.try_take(PoolKind::Message, 300).unwrap();

    // A waiting history take is woken by a rise of the credit, and then takes.
    let (count, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(pool.poll_take(PoolKind::History, 300, &mut cx).is_pending());
    assert!(pool.poll_take(PoolKind::History, 300, &mut cx).is_pending());
    drop((live, message));
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        0,
        "live bytes back wake no history take"
    );
    credit.set(0);
    assert_eq!(count.0.load(Ordering::SeqCst), 0, "no rise, no wake");
    assert_eq!(credit.set(5_000), 1_000, "clamped to the cap");
    assert_eq!(credit.get(), 1_000, "the clamped value is the credit");
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        1,
        "one wake for one waiting task"
    );
    let Poll::Ready(Some(mut history)) = pool.poll_take(PoolKind::History, 300, &mut cx) else {
        panic!("the history take fits after the rise");
    };

    // A credit below the bytes in flight revokes nothing and blocks new takes.
    credit.set(100);
    assert_eq!(history.bytes(), 300);
    assert_eq!(pool.in_use(PoolKind::History), 300);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert!(pool.poll_take(PoolKind::History, 1, &mut cx).is_pending());

    // Bytes that come back wake the waiter; the take fits once in-use is under the credit again.
    history.shrink_to(50);
    assert_eq!(count.0.load(Ordering::SeqCst), 2);
    let Poll::Ready(Some(small)) = pool.poll_take(PoolKind::History, 50, &mut cx) else {
        panic!("50 + 50 fits a credit of 100");
    };
    drop((history, small));
    assert_eq!(pool.in_use(PoolKind::History), 0);

    // A request larger than the cap never fits: no wait.
    assert!(matches!(
        pool.poll_take(PoolKind::History, 1_001, &mut cx),
        Poll::Ready(None)
    ));

    // A request of exactly the cap can fit: it waits for the credit, and takes once the credit is the cap.
    assert!(
        pool.poll_take(PoolKind::History, 1_000, &mut cx)
            .is_pending()
    );
    credit.set(1_000);
    let Poll::Ready(Some(whole)) = pool.poll_take(PoolKind::History, 1_000, &mut cx) else {
        panic!("a take of the whole cap fits a credit equal to the cap");
    };
    assert_eq!(pool.in_use(PoolKind::History), 1_000);
    drop(whole);
}

/// A waiter that must end at credit 0 (a `REQ` walk that waits for a new permit) holds nothing and waits for more bytes
/// than the credit; only the drop of the credit can tell it to end, so the drop wakes it.
/// Source of truth: the wake count of a waker that the test made, against the credit values it set.
#[test]
fn credit_drop_wakes_a_history_waiter() {
    let pool = Pool::new(1_000, 10_000, 1_000);
    let credit = pool.credit();
    credit.set(1);
    let (count, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(
        pool.poll_take(PoolKind::History, 4_013, &mut cx)
            .is_pending()
    );
    assert_eq!(
        pool.in_use(PoolKind::History),
        0,
        "the waiter holds nothing"
    );

    credit.set(0);
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        1,
        "the drop wakes the waiter"
    );
    credit.set(0);
    assert_eq!(count.0.load(Ordering::SeqCst), 1, "no change, no wake");

    // A hostile value is clamped to the cap; the drop from the cap back to 0 is a change and wakes the waiter.
    assert!(
        pool.poll_take(PoolKind::History, 20_000, &mut cx)
            .is_ready()
    );
    assert!(
        pool.poll_take(PoolKind::History, 9_999, &mut cx)
            .is_pending()
    );
    assert_eq!(credit.set(u64::MAX), 10_000);
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        2,
        "the rise wakes the waiter"
    );
    let Poll::Ready(Some(held)) = pool.poll_take(PoolKind::History, 9_999, &mut cx) else {
        panic!("9,999 B fit a credit of 10,000 B");
    };
    assert!(pool.poll_take(PoolKind::History, 2, &mut cx).is_pending());
    assert_eq!(credit.set(0), 0);
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        3,
        "the drop from the cap wakes the waiter"
    );
    drop(held);
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// Race: waiters register on other threads, and the governor drops the credit while they wait; each waiter that
/// registered before the drop is woken once by it, and none takes. Source of truth: one counting waker per thread.
#[test]
fn credit_drop_wakes_every_waiter_of_other_threads() {
    const WAITERS: usize = 8;
    let pool = Pool::new(1_000, 10_000, 1_000);
    let credit = pool.credit();
    credit.set(100);
    let registered = Arc::new(Barrier::new(WAITERS + 1));
    let dropped = Arc::new(Barrier::new(WAITERS + 1));
    let threads: Vec<_> = (0..WAITERS)
        .map(|_| {
            let (pool, registered, dropped) = (pool.clone(), registered.clone(), dropped.clone());
            std::thread::spawn(move || {
                let (count, waker) = counting_waker();
                let pending = pool
                    .poll_take(PoolKind::History, 101, &mut Context::from_waker(&waker))
                    .is_pending();
                registered.wait();
                dropped.wait();
                (pending, count.0.load(Ordering::SeqCst))
            })
        })
        .collect();
    registered.wait();
    credit.set(0);
    dropped.wait();
    for thread in threads {
        assert_eq!(
            thread.join().unwrap(),
            (true, 1),
            "each waiter waits, then wakes once"
        );
    }
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// Property: pools that get smaller take no permit back and give nothing until what is in use fits; the credit stays, at
/// most at the new cap; a waiter that can never fit any more ends, and one that fits a larger pool gets its bytes; both
/// gauges of the capacity follow. Source of truth: docs/spec/flow.md#sizes-follow; the bytes by
/// hand.
#[test]
fn pools_take_a_new_size() {
    let mut registry = Registry::default();
    let metrics = bigbrotr_core::metrics::register(&mut registry);
    let pool = Pool::with_metrics(100, 200, 50, &metrics);
    pool.credit().set(180);
    let live = pool.try_take(PoolKind::Live, 80).unwrap();
    let history = pool.try_take(PoolKind::History, 150).unwrap();
    let (wakes, waker) = counting_waker();
    let mut cx = Context::from_waker(&waker);
    for (kind, bytes) in [(PoolKind::Live, 60), (PoolKind::History, 120)] {
        assert!(pool.poll_take(kind, bytes, &mut cx).is_pending());
    }

    pool.resize(50, 100);
    assert_eq!(wakes.0.load(Ordering::SeqCst), 2);
    assert_eq!((pool.credit().get(), pool.credit().cap()), (100, 100));
    assert_eq!(pool.in_use(PoolKind::Live), 80);
    assert_eq!(pool.in_use(PoolKind::History), 150);
    for (kind, bytes) in [(PoolKind::Live, 60), (PoolKind::History, 120)] {
        assert!(matches!(
            pool.poll_take(kind, bytes, &mut cx),
            Poll::Ready(None)
        ));
        assert!(pool.try_take(kind, 1).is_none());
    }
    let scraped = scrape(&registry);
    assert_eq!(capacity_of(&scraped, PoolKind::Live), Some(50));
    assert_eq!(capacity_of(&scraped, PoolKind::History), Some(100));
    assert_eq!(capacity_of(&scraped, PoolKind::Message), Some(50));
    drop((live, history));
    drop(pool.try_take(PoolKind::Live, 50).unwrap());

    pool.resize(300, 400);
    assert_eq!(pool.credit().get(), 100, "only the governor raises it");
    assert_eq!(pool.credit().set(u64::MAX), 400);
    drop(pool.try_take(PoolKind::History, 400).unwrap());
    drop(pool.try_take(PoolKind::Live, 300).unwrap());
}

/// A history request reserves its worst case, and each message of the answer is moved out of
/// that reservation; at credit 0 a new take fails, but the move does not, so a spot check answer is read
/// (docs/spec/flow.md#permits, item 3). Source of truth: the hand-made byte counts below.
#[test]
fn split_reads_from_the_reservation_at_credit_zero() {
    let pool = Pool::new(1_000, 10_000, 1_000);
    let credit = pool.credit();
    credit.set(10_000);
    let mut reservation = pool.try_take(PoolKind::History, 5_000).unwrap();
    credit.set(0);
    assert!(pool.try_take(PoolKind::History, 1).is_none());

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
        "bytes back wake the waiter"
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
    pool.credit().set(100_000);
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
        session: SessionId(5),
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
    pool.credit().set(100_000);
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
    pool.credit().set(4 * 1024 * 1024);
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
/// actor does not read its socket); at credit 0 a new history take fails, a split of the held reservation still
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

    pool.credit().set(len);
    let mut reservation = pool.try_take(PoolKind::History, len).unwrap();
    pool.credit().set(0);
    assert!(pool.try_take(PoolKind::History, 1).is_none(), "credit 0");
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
        1 => (0..3usize, huge).prop_map(|(k, b)| Op::Take(k, b)),
    ]
}

/// Whether `bytes` more fit in `kind` by the model; a sum past `u64::MAX` never fits.
fn fits(model: &Model, kind: PoolKind, bytes: u64) -> bool {
    model
        .used(kind)
        .checked_add(bytes)
        .is_some_and(|u| u <= model.limit(kind))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    // Property: after each take (by `try_take` or by `poll_take`, which never registers a byte for a waiting take),
    // shrink, split, drop and credit change, the text of the registry has `bb_permits_bytes{pool}`
    // equal to the bytes of the permits the test holds of that pool, and the capacity equal to the size given to the
    // constructor (history: its cap); a take larger than a pool, up to `u64::MAX`, changes no gauge; after
    // the last drop each pool reads 0.
    // Source of truth: the ledger of the test (the bytes of each permit it holds) and the constructor sizes, never
    // the numbers of `Pool`; the OpenMetrics text that a scrape gets.
    #[test]
    fn gauges_follow_the_pools(ops in proptest::collection::vec(gauge_op(), 0..200)) {
        let mut registry = Registry::default();
        let metrics = bigbrotr_core::metrics::register(&mut registry);
        let pool = Pool::with_metrics(LIVE, HISTORY_CAP, MESSAGE, &metrics);
        let credit = pool.credit();
        let mut permits: Vec<Permit> = Vec::new();
        let mut model = Model { held: Vec::new(), credit: 0 };
        for op in ops {
            match op {
                Op::Take(k, bytes) => {
                    let kind = KINDS[k];
                    let expected = fits(&model, kind, bytes);
                    let permit = if bytes % 2 == 0 {
                        pool.try_take(kind, bytes)
                    } else {
                        match pool.poll_take(kind, bytes, &mut Context::from_waker(Waker::noop())) {
                            Poll::Ready(permit) => permit,
                            Poll::Pending => None,
                        }
                    };
                    prop_assert_eq!(permit.is_some(), expected, "take {:?} {}", kind, bytes);
                    if let Some(permit) = permit {
                        permits.push(permit);
                        model.held.push((kind, bytes));
                    }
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
                Op::Credit(bytes) => {
                    model.credit = bytes.min(HISTORY_CAP);
                    credit.set(bytes);
                }
                Op::Shrink(..) | Op::Split(..) | Op::Drop(_) => {}
            }
            let scraped = scrape(&registry);
            prop_assert_eq!(scraped.len(), 6);
            for (kind, size) in KINDS.into_iter().zip([LIVE, HISTORY_CAP, MESSAGE]) {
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
    let held = std::future::poll_fn(|cx| pool.poll_take(PoolKind::Live, bytes, cx)).await;
    let all = std::future::poll_fn(|cx| pool.poll_take(PoolKind::Live, size, cx)).await;
    (held, all)
}

// Property: 8 threads take, shrink, split and drop permits of one pool at once, and cancel tasks that wait for
// a permit or hold one (a future polled once and dropped); a scraper thread reads the registry the whole time. No
// scrape reads a value above the size or below 0; at each quiescent point (every thread at a barrier) the gauge
// equals the bytes the threads hold by their own ledgers, and `Pool::in_use`; at the end each gauge of the three pools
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
