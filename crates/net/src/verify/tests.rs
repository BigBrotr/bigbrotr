#![allow(clippy::unwrap_used)]

use std::sync::Barrier;
use std::sync::atomic::AtomicUsize;

use futures_util::FutureExt;

use super::*;

/// Property: a pool of `n` threads runs `n` checks at once when that many wait, and never more; a check dropped
/// before its verdict still runs in its turn. Source of truth: the count of checks inside at each instant, kept
/// by the checks themselves; each round of 3 passes only when 3 are inside at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn at_most_threads_at_once() {
    let pool = Verify::new(NonZeroUsize::new(3).unwrap());
    let (inside, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let round = Arc::new(Barrier::new(3));
    let (done, finished) = std::sync::mpsc::channel();
    for _ in 0..12 {
        let (inside, most, round, done) = (
            Arc::clone(&inside),
            Arc::clone(&most),
            Arc::clone(&round),
            done.clone(),
        );
        let check = pool.run(move || {
            most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            round.wait();
            inside.fetch_sub(1, Ordering::SeqCst);
            done.send(()).unwrap();
        });
        // Polled once, so the check waits in the pool, then dropped before its verdict.
        let _ = check.now_or_never();
    }
    tokio::task::spawn_blocking(move || {
        for _ in 0..12 {
            finished.recv().unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(most.load(Ordering::SeqCst), 3);
}
