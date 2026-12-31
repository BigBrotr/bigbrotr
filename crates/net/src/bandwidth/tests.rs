// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::task::JoinHandle;

use super::{Bandwidth, KIB, Take};
use crate::addr::TokioClock;

fn budget(rate: u64) -> Bandwidth {
    Bandwidth::new(rate, Arc::new(TokioClock::default())).unwrap()
}

/// A take on its own task, polled until it waits in the queue.
async fn queued(b: &Bandwidth, bytes: u64) -> JoinHandle<Take> {
    let task = tokio::spawn(b.take(bytes));
    settle().await;
    task
}

/// Lets every task run without moving the paused clock.
async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

/// Property: `bandwidth = "0"` sets no budget. Source of truth: docs/spec/flow.md#governor, "Bandwidth".
#[tokio::test]
async fn zero_is_no_budget() {
    assert!(Bandwidth::new(0, Arc::new(TokioClock::default())).is_none());
}

/// Property: the budget is empty at the start and fills at the rate: 1 KiB at 10 KiB/s comes after 100 ms, not
/// before. Source of truth: the rate, by hand.
#[tokio::test(start_paused = true)]
async fn starts_empty_and_fills_at_the_rate() {
    let b = budget(10 * KIB);
    let take = queued(&b, KIB).await;
    tokio::time::advance(Duration::from_millis(99)).await;
    settle().await;
    assert!(!take.is_finished(), "1 KiB came before 100 ms of 10 KiB/s");
    tokio::time::advance(Duration::from_millis(1)).await;
    settle().await;
    assert!(take.is_finished());
    assert_eq!(take.await.unwrap().bytes(), KIB);
}

/// Property: the budget holds at most 1 s of the rate, in whole KiB, and a first take is at most that: after 10 s
/// idle a take of 10 budgets gets one budget at once, and then 1 KiB waits. Source of truth: the size, by hand
/// (2,500 B/s holds 2 KiB).
#[tokio::test(start_paused = true)]
async fn holds_at_most_one_second() {
    let b = budget(2_500);
    assert_eq!(b.size(), 2 * KIB);
    tokio::time::advance(Duration::from_secs(10)).await;
    settle().await;
    let mut all = queued(&b, 10 * b.size()).await.await.unwrap();
    assert_eq!(all.bytes(), 2 * KIB);
    all.spend(all.bytes());
    let more = queued(&b, KIB).await;
    assert!(!more.is_finished(), "the budget held more than 1 s");
}

/// Property: takes are given first in, first out: a small take queued after a large one waits for it, so small
/// takes never starve a large one. Source of truth: the order of the calls.
#[tokio::test(start_paused = true)]
async fn first_in_first_out() {
    let b = budget(10 * KIB);
    let large = queued(&b, 10 * KIB).await;
    let small = queued(&b, KIB).await;
    tokio::time::advance(Duration::from_millis(500)).await;
    settle().await;
    assert!(
        !large.is_finished() && !small.is_finished(),
        "the small take passed the large one"
    );
    tokio::time::advance(Duration::from_millis(500)).await;
    settle().await;
    assert!(large.is_finished() && !small.is_finished());
    tokio::time::advance(Duration::from_millis(100)).await;
    settle().await;
    assert!(small.is_finished());
}

/// Property: the KiB given never pass the rate times the time, with a rate that is no whole KiB: takes of 1 KiB
/// spent at once for 100 s of 1,500 B/s get 146 KiB, the floor of 150,000 B. Source of truth: the rate, by hand.
#[tokio::test(start_paused = true)]
async fn given_never_passes_rate_times_time() {
    let b = budget(1_500);
    let given = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&given);
    let taker = b.clone();
    let task = tokio::spawn(async move {
        loop {
            let mut t = taker.take(KIB).await;
            count.fetch_add(t.bytes(), Ordering::SeqCst);
            t.spend(t.bytes());
        }
    });
    tokio::time::sleep(Duration::from_secs(100)).await;
    settle().await;
    task.abort();
    assert_eq!(given.load(Ordering::SeqCst), 146 * KIB);
}

/// Property: what a take did not spend goes back in whole KiB, the fraction lost, and never above the size.
/// Source of truth: the rounding of the spec, by hand.
#[tokio::test(start_paused = true)]
async fn returns_round_down() {
    let b = budget(4 * KIB);
    tokio::time::advance(Duration::from_secs(1)).await;
    settle().await;
    let mut t = queued(&b, 3 * KIB).await.await.unwrap();
    t.spend(1_500);
    drop(t);
    // 1 KiB left in the budget and 1 KiB of the 1,572 B back: 2 KiB at once, not 3.
    let two = queued(&b, 2 * KIB).await;
    assert!(two.is_finished());
    let one = queued(&b, KIB).await;
    assert!(!one.is_finished(), "a fraction of a KiB came back");
}
