//! Property: an actor whose relay keeps failing connects again on the failure ladder of
//! docs/spec/collect.md#backoff: 2 s doubling up to 15 min in the first hour of the run, then 1 h up to 24 h, then
//! 6 h, each wait within ±20%. On a paused tokio clock, with no sleep: the clock moves while the actor waits.
//! Source of truth: the time of each connection attempt (one lookup of the relay's name each, a name with no
//! address), and the ladder table written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod retry {
    use std::time::Duration;

    use tokio::time::Instant;

    use bigbrotr_core::Method;

    use crate::common::actor::{config, replay, spawn};

    const HOUR: Duration = Duration::from_secs(3_600);

    /// The wait after the failure at `since` from the first failure of the run, which is failure number `n`.
    fn base(n: u32, since: Duration) -> Duration {
        if since < HOUR {
            Duration::from_secs((2u64 << (n - 1).min(20)).min(900))
        } else if since < 24 * HOUR {
            HOUR
        } else {
            6 * HOUR
        }
    }

    #[tokio::test(start_paused = true)]
    async fn ladder() {
        let mut run = spawn(None, None);
        let mut at: Vec<Instant> = Vec::new();
        // Past 24 h and two 6 h waits.
        while at.last().is_none_or(|t| *t - at[0] < 37 * HOUR) {
            at.push(run.lookups.recv().await.unwrap());
        }
        let mut seen = [false; 3];
        for (k, pair) in at.windows(2).enumerate() {
            let n = u32::try_from(k + 1).unwrap();
            let since = pair[0] - at[0];
            let want = base(n, since);
            let waited = pair[1] - pair[0];
            assert!(
                want * 4 / 5 <= waited && waited <= want * 6 / 5,
                "failure {n} at {since:?}: waited {waited:?}, want {want:?} ± 20%"
            );
            seen[usize::from(since >= HOUR) + usize::from(since >= 24 * HOUR)] = true;
        }
        assert_eq!(seen, [true; 3]);
        assert!(
            run.reports.try_recv().is_err(),
            "no session without a socket"
        );
    }

    /// A successful request (an `EOSE`) ends the run of failures: after three failed attempts the relay serves again,
    /// and when it goes away again the first wait is 2 s ± 20%, not the fourth step of the old run.
    #[tokio::test(start_paused = true)]
    #[cfg_attr(not(feature = "test-dial"), ignore = "needs the feature test-dial")]
    async fn success_resets_ladder() {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.lookups.recv().await.unwrap();
        run.open().await;
        net.kill(0).await;
        run.end().await;
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(run.lookups.recv().await.unwrap());
        }
        // Waits of 2 s, 4 s, then 8 s: the run grows while the relay is away.
        let third = at[2] - at[1];
        assert!(Duration::from_millis(6_400) <= third && third <= Duration::from_millis(9_600));
        net.restart(0).await.unwrap();
        // The next attempt connects: the recovery and the live session open.
        run.lookups.recv().await.unwrap();
        let (gap, live) = (run.open().await, run.open().await);
        assert_eq!((gap.method, live.method), (Method::Req, Method::Live));
        net.kill(0).await;
        // The live session ends (the recovery got its `EOSE` before).
        run.end().await;
        let gone = Instant::now();
        let next = run.lookups.recv().await.unwrap() - gone;
        assert!(
            Duration::from_millis(1_600) <= next && next <= Duration::from_millis(2_400),
            "{next:?}"
        );
    }
}
