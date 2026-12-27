//! Property: the verify pool (docs/spec/collect.md#role, docs/spec/flow.md#path, step 4) checks the copies that the
//! actors send it, first in, first out, and counts the time its threads worked: a pool fed without pause is busy, an
//! idle one is not (docs/spec/flow.md#status, the bottleneck rule, step 2: `admission`). The busy time is real time,
//! so `pool_busy_time` reads the monotonic clock of the process; its bounds hold under any load (see there). Sources of
//! truth: `core::verify::admit` run by the test on its own task, the clock of the process, and the byte permits of the
//! copies.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

// The tests sit in `mod verify` so that their names are `verify::<name>`, the names of the issue.
mod verify {
    use std::collections::HashMap;
    use std::num::NonZeroUsize;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::verify::{Admitted, Check, Reject, admit};
    use bigbrotr_core::{Event, EventId, KindPolicy, Level, Method, Received, RelayId, SessionId};
    use bigbrotr_net::verify::Verify;
    use bigbrotr_replay::fixtures;
    use futures_util::FutureExt;
    use futures_util::stream::{FuturesUnordered, StreamExt};

    /// The start value of `max_event_size` (docs/spec/config.md#event-size).
    const MAX_EVENT_SIZE: u32 = 512 << 10;

    /// The byte permits of the copies: room for every copy of a test.
    fn permits() -> Pool {
        let pool = Pool::new(0, 1 << 30, 0);
        pool.credit().set(1 << 30);
        pool
    }

    /// The copy of `e` as a history request of an actor reads it, under a permit of its bytes from `permits`.
    fn copy(e: &Event, permits: &Pool) -> Received {
        let raw = bytes::Bytes::from(e.to_json());
        let len = u64::try_from(raw.len()).unwrap();
        Received {
            relay: RelayId(7),
            session: SessionId(1),
            method: Method::Req,
            access: bigbrotr_core::Access::Anon,
            raw,
            recv_ms: 1_700_000_000_000,
            permit: permits.try_take(PoolKind::History, len).unwrap(),
        }
    }

    /// The check of an actor, as `actor::Running::admit` sends it to the pool: every kind at `full` and no known id,
    /// so each copy gets the full Schnorr check; the copy comes back with its verdict.
    fn check(
        pool: &Verify,
        r: Received,
        policy: &Arc<KindPolicy>,
    ) -> impl Future<Output = (Received, Result<Admitted, Reject>)> {
        let policy = Arc::clone(policy);
        pool.run(move || {
            let verdict = admit(&r, &policy, MAX_EVENT_SIZE, |_| None);
            (r, verdict)
        })
    }

    /// A pool of 1 thread fed copies without pause reports a worked time of at least 90% of the time that passed, and
    /// an idle pool less than 10%. The pool gets 20,000 copies at once; the busy span runs from the verdict of copy
    /// 2,500 to that of copy 17,500, so 2,500 copies still wait at its end and the thread never waits for one inside
    /// it. Each reading takes the clock on the side that makes the share smaller (the clock first at the start, last at
    /// the end). The thread counts all of its time from one verdict to the next, also a time in which the system
    /// stopped it; only the turn that runs at the second reading is not counted yet, so the span is long (about 1 s on
    /// the development host, 1.0 of it worked) and a stop of the thread there of a whole scheduler slice costs about
    /// 1%. The idle span is the time in which the test checks the same copies itself, on its own task: the pool works
    /// nothing then. Source of truth: the monotonic clock of the process, and `admit` run by the test, which gives each
    /// copy the verdict that the pool gave.
    #[tokio::test]
    async fn pool_busy_time() {
        const COPIES: usize = 20_000;
        let events = fixtures::synthetic(COPIES);
        let (bytes, policy) = (permits(), Arc::new(KindPolicy::all(Level::Full)));
        let pool = Verify::new(NonZeroUsize::MIN);
        assert_eq!(pool.threads(), 1);
        let start = Instant::now();
        let mut checks: FuturesUnordered<_> = events
            .iter()
            .map(|e| check(&pool, copy(e, &bytes), &policy))
            .collect();
        let mut done = Vec::with_capacity(COPIES);
        let (mut from, mut to) = (None, None);
        while let Some(checked) = checks.next().await {
            done.push(checked);
            if done.len() == COPIES / 8 {
                let at = Instant::now();
                from = Some((at, pool.worked()));
            }
            if done.len() == 7 * COPIES / 8 {
                let worked = pool.worked();
                to = Some((Instant::now(), worked));
            }
        }
        let (all, worked) = (start.elapsed(), pool.worked());
        let ((t0, w0), (t1, w1)) = (from.unwrap(), to.unwrap());
        let (busy, span) = ((w1 - w0).as_secs_f64(), (t1 - t0).as_secs_f64());
        assert!(busy >= 0.9 * span, "worked {busy} s of {span} s");
        // One thread works at most the time that passed.
        assert!(worked <= all, "worked {worked:?} in {all:?}");

        let (t2, w2) = (Instant::now(), pool.worked());
        let verdicts: HashMap<EventId, Check> = done
            .iter()
            .map(|(r, verdict)| {
                let copy = verdict.as_ref().unwrap();
                let own = admit(r, &policy, MAX_EVENT_SIZE, |_| None).unwrap();
                assert_eq!(
                    (own.event().id, own.check(), own.fingerprint()),
                    (copy.event().id, copy.check(), copy.fingerprint())
                );
                (copy.event().id, copy.check())
            })
            .collect();
        let (w3, t3) = (pool.worked(), Instant::now());
        let (idle, span) = ((w3 - w2).as_secs_f64(), (t3 - t2).as_secs_f64());
        assert!(idle < 0.1 * span, "worked {idle} s of {span} s while idle");
        assert_eq!(verdicts.len(), COPIES);
        assert!(verdicts.values().all(|c| *c == Check::Full));
        drop(done);
        assert_eq!(bytes.in_use(PoolKind::History), 0);
    }

    /// Hostile: a relay that floods copies with false signatures, each a full Schnorr check, takes the pool's one
    /// thread for one copy at a time: its part sends the next only after the verdict of the last, and the pool takes
    /// copies first in, first out. So the copy of another relay sent during the flood waits behind at most 1 copy of
    /// the flood: the one in the pool when it came. Every copy of the flood is `bad_sig`, and counts as worked. Source
    /// of truth: the count of the flood's checks, kept by the checks on the thread of the pool, where no wait of the
    /// test's own task adds to it, and the signatures broken by the test.
    #[tokio::test]
    async fn flood_waits_its_turn() {
        let events = fixtures::synthetic(201);
        let (bytes, policy) = (permits(), Arc::new(KindPolicy::all(Level::Full)));
        let pool = Verify::new(NonZeroUsize::MIN);
        let flooded = Arc::new(AtomicUsize::new(0));
        let flood = async {
            for e in &events[..200] {
                let mut forged = e.clone();
                forged.sig[0] ^= 1;
                let r = copy(&forged, &bytes);
                let (policy, flooded) = (Arc::clone(&policy), Arc::clone(&flooded));
                let verdict = pool.run(move || {
                    let verdict = admit(&r, &policy, MAX_EVENT_SIZE, |_| None).map(|_| ());
                    flooded.fetch_add(1, Ordering::SeqCst);
                    verdict
                });
                assert_eq!(verdict.await, Err(Reject::BadSig));
            }
        };
        let other = async {
            while flooded.load(Ordering::SeqCst) < 50 {
                tokio::task::yield_now().await;
            }
            let r = copy(&events[200], &bytes);
            let (policy, flooded) = (Arc::clone(&policy), Arc::clone(&flooded));
            let before = flooded.load(Ordering::SeqCst);
            let checked = pool.run(move || {
                let passed = flooded.load(Ordering::SeqCst) - before;
                let verdict = admit(&r, &policy, MAX_EVENT_SIZE, |_| None).unwrap();
                (verdict.check(), passed)
            });
            checked.await
        };
        let both = async { tokio::join!(flood, other) };
        let ((), (verdict, passed)) = tokio::time::timeout(Duration::from_secs(180), both)
            .await
            .expect("the pool lost a check");
        assert_eq!(verdict, Check::Full);
        assert!(
            passed <= 1,
            "the other copy waited behind {passed} of the flood"
        );
        assert_eq!(flooded.load(Ordering::SeqCst), 200);
        assert!(pool.worked() > Duration::ZERO);
    }

    /// Race: an actor that stops while its copies wait in the pool drops their checks before the verdict. Each check
    /// still runs in its turn and drops its copy there, so every permit returns to its pool, and the pool serves the
    /// next check. Source of truth: the byte pool's own count, and first in, first out on one thread: when the last
    /// check gives its verdict, every check before it has run.
    #[tokio::test]
    async fn dropped_checks_give_their_permits_back() {
        let events = fixtures::synthetic(101);
        let (bytes, policy) = (permits(), Arc::new(KindPolicy::all(Level::Full)));
        let pool = Verify::new(NonZeroUsize::MIN);
        for e in &events[..100] {
            // Polled once, so the copy is in the pool, then dropped before its verdict.
            drop(check(&pool, copy(e, &bytes), &policy).now_or_never());
        }
        let last = copy(&events[100], &bytes);
        let held = last.permit.bytes();
        let (r, verdict) = check(&pool, last, &policy).await;
        assert_eq!(verdict.unwrap().event().id, events[100].id);
        assert_eq!(bytes.in_use(PoolKind::History), held);
        drop(r);
        assert_eq!(bytes.in_use(PoolKind::History), 0);
    }
}
