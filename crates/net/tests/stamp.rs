//! Property: a live copy carries the instant at which its frame ended its last wait in the actor: the live byte
//! permit of its message (docs/spec/flow.md#permits), the id of the session that it opens. collect moves W up to 1 s
//! before an instant at which no copy is on its channel (`collect::admit`, `GRACE_MS`), and W is "the receive time up
//! to which every live row of every relay is in a confirmed epoch" (docs/spec/collect.md, W). So a copy that carried
//! the instant at which it was read, before such a wait, could reach admission with a receive time before a W that
//! collect has sent.
//! Source of truth: the paused clock of the test, which moves only when the test moves it while the actor waits; the
//! frames of a relay scripted here in the NIP-01 form; the session ids that the test hands out; and the rule of W,
//! written here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod stamp` so that their names are `stamp::<name>`.
mod stamp {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Semaphore;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;

    use bigbrotr_core::permit::{Permit, Pool, PoolKind};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::verify::Admitted;
    use bigbrotr_core::{Event, Method, SessionId};
    use bigbrotr_net::actor::{Ids, Report, SessionOpen, Stop};
    use bigbrotr_net::addr::Clock;
    use bigbrotr_replay::fixtures;

    use crate::common::actor::{Counter, POOL_BYTES, Run, spawn_with};

    /// collect moves W to this many milliseconds before an instant at which no report waits on its channel
    /// (`collect::admit::GRACE_MS`, written here by hand).
    const GRACE_MS: i64 = 1_000;
    /// Turns of the runtime in which the actor, with the clock held, reads what the relay wrote and reaches its wait.
    const TURNS: usize = 1_000;
    /// How long a test keeps the actor waiting: far more than `GRACE_MS`.
    const WAIT: Duration = Duration::from_secs(5);

    fn event_msg(e: &Event) -> String {
        format!(
            r#"["EVENT","live",{}]"#,
            String::from_utf8(e.to_json()).unwrap()
        )
    }

    /// A wait of the scripted relay ends by itself on the paused clock: the frame it waits for is on loopback at
    /// once, so 30 s of the clock without it means that the actor never sent it.
    async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .unwrap_or_else(|_| panic!("no {what}"))
    }

    /// The actor of a relay scripted here, with `pool` and `ids`, after it asked the live `REQ`.
    async fn scripted(pool: Pool, ids: Arc<dyn Ids>) -> (Run, WebSocketStream<TcpStream>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let run = spawn_with(listener.local_addr().unwrap(), pool, ids);
        let (tcp, _) = bounded("dial", listener.accept()).await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut relay = bounded("upgrade", tokio_tungstenite::accept_async(tcp))
            .await
            .unwrap();
        let req = bounded("live REQ", relay.next()).await.unwrap().unwrap();
        assert_eq!(req, Message::text(r#"["REQ","live",{"limit":0}]"#));
        (run, relay)
    }

    /// A live pool with room for one message of `events` at a time, and a live session that runs.
    async fn live(events: &[Event]) -> (Run, WebSocketStream<TcpStream>) {
        let room = events.iter().map(|e| event_msg(e).len()).max().unwrap();
        let pool = Pool::new(u64::try_from(room).unwrap(), POOL_BYTES, POOL_BYTES);
        pool.credit().set(POOL_BYTES);
        let (mut run, mut relay) = scripted(pool, Arc::new(Counter::default())).await;
        relay
            .send(Message::text(r#"["EOSE","live"]"#))
            .await
            .unwrap();
        let Report::SessionOpen(open) = run.held().await else {
            panic!("want the live session");
        };
        assert_eq!(open.method, Method::Live);
        (run, relay)
    }

    /// The relay floods: every message of `events` in one write, so the actor reads the next frame right after it
    /// sent the copy of the one before, and then waits for its permit.
    async fn flood(relay: &mut WebSocketStream<TcpStream>, events: &[Event]) {
        for e in events {
            relay.feed(Message::text(event_msg(e))).await.unwrap();
        }
        relay.flush().await.unwrap();
    }

    fn copy(r: Report) -> (Admitted, Permit) {
        match r {
            Report::Copy { copy, permit } => (copy, permit),
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// With the clock held, the actor runs until it waits, and nothing reaches the channel: collect, which moves W
    /// at each tick with an empty channel, moves it while the actor waits.
    async fn waits(run: &mut Run) {
        for _ in 0..TURNS {
            tokio::task::yield_now().await;
        }
        let r = run.reports.try_recv();
        assert!(r.is_err(), "the actor did not wait: {r:?}");
    }

    fn now_ms(run: &Run) -> i64 {
        run.clock.unix_ms()
    }

    /// The box of #1315: the live pool is full of a copy that waits for its fallback answer; the next frame, read
    /// before W moves, waits for its permit while W moves past the instant at which it was read. Its copy carries the
    /// instant at which its permit came, after that W.
    #[tokio::test(start_paused = true)]
    async fn live_copy_after_its_permit() {
        let events = fixtures::synthetic(2);
        let (mut run, mut relay) = live(&events).await;
        flood(&mut relay, &events).await;
        let held = copy(run.held().await);
        assert_eq!(held.0.event().id, events[0].id);
        assert_eq!(run.pool.in_use(PoolKind::Live), held.1.bytes());
        waits(&mut run).await;
        tokio::time::advance(WAIT).await;
        // Collect finds its channel empty now and sends this W.
        let permit_ms = now_ms(&run);
        let w = permit_ms - GRACE_MS;
        // The answer comes: the permit of the first copy goes back, and the second frame gets its room.
        drop(held);
        let (second, _) = copy(run.held().await);
        assert_eq!(second.event().id, events[1].id);
        assert_eq!(second.method(), Method::Live);
        assert!(
            second.recv_ms() > w,
            "a live copy reached admission at {} ms, at or before W = {w} ms",
            second.recv_ms()
        );
        assert_eq!(second.recv_ms(), permit_ms);
    }

    /// A relay floods a pool with room for one message: each frame waits for the copy before it to give its permit
    /// back. Every copy comes, in the order of the relay, each at the instant at which its permit came, after every
    /// W that collect sent while it waited; the pool never holds more than its room. Five waits of 5 s are more than
    /// 10 s unread: the pause limit ends the live session at the start of the first wait (docs/spec/collect.md#live),
    /// and the copies after it are still `live` copies, of no session.
    #[tokio::test(start_paused = true)]
    async fn flood_waits_for_room() {
        let events = fixtures::synthetic(6);
        let (mut run, mut relay) = live(&events).await;
        let room = run.pool.size(PoolKind::Live);
        let stall_ms = now_ms(&run);
        flood(&mut relay, &events).await;
        let mut held = copy(run.held().await);
        assert_eq!(held.0.event().id, events[0].id);
        let mut ended = None;
        for e in &events[1..] {
            assert!(run.pool.in_use(PoolKind::Live) <= room);
            waits(&mut run).await;
            tokio::time::advance(WAIT).await;
            // The actor runs the timers of the advance first: the pause limit can end the session there.
            for _ in 0..TURNS {
                tokio::task::yield_now().await;
            }
            if let Ok(r) = run.reports.try_recv() {
                let Report::SessionEnd(end) = r else {
                    panic!("want the end of the live session, got {r:?}");
                };
                assert!(ended.replace(end).is_none(), "a second session end");
            }
            let permit_ms = now_ms(&run);
            drop(held);
            held = copy(run.held().await);
            assert_eq!(held.0.event().id, e.id);
            assert_eq!(held.0.method(), Method::Live);
            assert_eq!(held.0.recv_ms(), permit_ms);
            assert!(held.0.recv_ms() > permit_ms - GRACE_MS);
        }
        let ended = ended.expect("the pause limit ends the live session");
        assert_eq!(
            (ended.status, ended.ended_ms, ended.found),
            (Status::Interrupted, stall_ms, 3)
        );
        drop(held);
        assert_eq!(run.pool.in_use(PoolKind::Live), 0);
        drop(relay);
    }

    /// A stop while a frame waits for its permit: the frame gives no copy, the live session ends `ok` with the one
    /// copy that it gave at the instant reading stopped, when that frame began to wait, not at the stop
    /// (docs/spec/collect.md#live, "Who sets the status"), and every pool is at 0 once that copy is dropped.
    #[tokio::test(start_paused = true)]
    async fn stop_while_a_frame_waits() {
        let events = fixtures::synthetic(2);
        let (mut run, mut relay) = live(&events).await;
        let stall_ms = now_ms(&run);
        flood(&mut relay, &events).await;
        let held = copy(run.held().await);
        waits(&mut run).await;
        tokio::time::advance(WAIT).await;
        let pool = run.pool.clone();
        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(end)] = rest.as_slice() else {
            panic!("want only the end of the live session: {rest:?}");
        };
        assert_eq!(
            (end.status, end.ended_ms, end.found),
            (Status::Ok, stall_ms, 1)
        );
        assert_eq!(pool.in_use(PoolKind::Live), held.1.bytes());
        drop(held);
        for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
            assert_eq!(pool.in_use(kind), 0, "{kind:?}");
        }
        drop(relay);
    }

    /// The relay goes silent after a frame that waited for its permit: two missed pongs end the live session at its
    /// last frame (docs/spec/collect.md#backoff), and that frame is held from the instant of its copy, so the session
    /// ends at that copy and never before it.
    #[tokio::test(start_paused = true)]
    async fn silence_after_a_wait_ends_at_the_last_copy() {
        let events = fixtures::synthetic(2);
        let (mut run, mut relay) = live(&events).await;
        flood(&mut relay, &events).await;
        let held = copy(run.held().await);
        waits(&mut run).await;
        // Under the pause limit: the session reads on after the wait.
        tokio::time::advance(WAIT).await;
        drop(held);
        let (last, _) = copy(run.held().await);
        // The relay side is not read from here on, so no pong answers a ping.
        let end = run.end().await;
        assert_eq!(end.status, Status::Interrupted);
        assert_eq!(end.ended_ms, last.recv_ms());
        drop(relay);
    }

    /// Session ids 1, 2, 3, …, one each time the test opens the gate; `asked` counts the requests.
    struct Gate {
        open: Semaphore,
        asked: AtomicU64,
        given: AtomicU64,
    }

    impl Ids for Gate {
        fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
            Box::pin(async move {
                self.asked.fetch_add(1, Ordering::Relaxed);
                self.open.acquire().await.unwrap().forget();
                SessionId(self.given.fetch_add(1, Ordering::Relaxed) + 1)
            })
        }
    }

    /// A relay with no `EOSE`: its first event after 30 s starts the live session (docs/spec/collect.md#live), and
    /// that session waits for its id (in collect, a block of the PostgreSQL sequence) while W moves. The session
    /// starts at the instant at which the event was read; the copy carries the instant at which the id came.
    #[tokio::test(start_paused = true)]
    async fn first_event_waits_for_its_session_id() {
        let gate = Arc::new(Gate {
            open: Semaphore::new(0),
            asked: AtomicU64::new(0),
            given: AtomicU64::new(0),
        });
        let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
        let (mut run, mut relay) = scripted(pool, gate.clone()).await;
        tokio::time::advance(Duration::from_secs(31)).await;
        let read_ms = now_ms(&run);
        let events = fixtures::synthetic(1);
        flood(&mut relay, &events).await;
        for _ in 0..TURNS {
            if gate.asked.load(Ordering::Relaxed) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(gate.asked.load(Ordering::Relaxed), 1, "no id asked");
        waits(&mut run).await;
        tokio::time::advance(WAIT).await;
        let id_ms = now_ms(&run);
        let w = id_ms - GRACE_MS;
        gate.open.add_permits(1);
        let Report::SessionOpen(SessionOpen {
            method, started_ms, ..
        }) = run.held().await
        else {
            panic!("want the live session");
        };
        assert_eq!((method, started_ms), (Method::Live, read_ms));
        let (first, _) = copy(run.held().await);
        assert_eq!(first.event().id, events[0].id);
        assert_eq!(first.method(), Method::Live);
        assert!(
            first.recv_ms() > w,
            "a live copy reached admission at {} ms, at or before W = {w} ms",
            first.recv_ms()
        );
        assert_eq!(first.recv_ms(), id_ms);
    }
}
