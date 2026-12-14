//! Property: the byte permits of docs/spec/flow.md#permits. Every byte taken returns; a pool never holds more than
//! its size (history: more than the credit at the time of a take); history never takes from live; a credit of 0
//! blocks history only, and a rise wakes a waiting history take; a split moves bytes inside one pool at any credit.
//! Source of truth: a model of the pools kept by the test (the bytes it asked for), not the numbers of `Pool`.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use proptest::prelude::*;

const KINDS: [PoolKind; 3] = [PoolKind::Live, PoolKind::History, PoolKind::Message];
const LIVE: u64 = 1_000;
const HISTORY_CAP: u64 = 2_000;
const MESSAGE: u64 = 500;

#[derive(Clone, Debug)]
enum Op {
    Take(usize, u64),
    Shrink(usize, u64),
    Grow(usize, u64),
    Split(usize, u64),
    Drop(usize),
    Credit(u64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3usize, 0..1_200u64).prop_map(|(k, b)| Op::Take(k, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Shrink(i, b)),
        (any::<usize>(), 0..800u64).prop_map(|(i, b)| Op::Grow(i, b)),
        (any::<usize>(), 0..1_200u64).prop_map(|(i, b)| Op::Split(i, b)),
        any::<usize>().prop_map(Op::Drop),
        (0..3_000u64).prop_map(Op::Credit),
    ]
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
                Op::Grow(i, bytes) if !permits.is_empty() => {
                    let i = i % permits.len();
                    let kind = model.held[i].0;
                    let expected = model.fits(kind, bytes);
                    prop_assert_eq!(permits[i].try_grow(bytes), expected, "grow {:?} {}", kind, bytes);
                    if expected {
                        model.held[i].1 += bytes;
                    }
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
                Op::Shrink(..) | Op::Grow(..) | Op::Split(..) | Op::Drop(_) => {}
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

    // A top-up stays in its own pool.
    let mut message = pool.try_take(PoolKind::Message, 60).unwrap();
    assert!(!message.try_grow(41));
    assert!(message.try_grow(40));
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

    // A credit below the bytes in flight revokes nothing and blocks new takes and top-ups.
    credit.set(100);
    assert_eq!(history.bytes(), 300);
    assert_eq!(pool.in_use(PoolKind::History), 300);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert!(!history.try_grow(1));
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

/// The finding on #601: a history request reserves its worst case, and each message of the answer is moved out of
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
    assert!(!reservation.try_grow(1));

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
