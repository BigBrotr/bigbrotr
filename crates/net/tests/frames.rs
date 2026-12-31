//! What a relay writes on the wire, byte for byte, as no replay relay does: a message in pieces, a length that nothing
//! fills, a payload that is cut. A lie in a frame costs bounded time and memory, and what came before it stays heard.
//! Source of truth: the frames of the test, made by RFC 6455, 5.2, behind a TLS front of its own.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::Event;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::reading::LooksAt;
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_net::actor::{Began, Ended, Report, Stop};
use bigbrotr_net::dial::Guard;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, sized_at, synthetic};
use common::actor::{POOL_BYTES, Run, Spawn, turn};
use common::raw::{Conn, Raw, frame, header, live_event};
use common::tls::{Front, LEAF, roots};
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::Message;

/// The part of a live message that needs no permit of the message pool.
const RESERVE: usize = 128 << 10;
/// The largest message of these tests.
const LARGEST: usize = 200 << 10;

struct Wss {
    raw: Raw,
    _front: Front,
    run: Run,
    conn: Conn,
    began: Began,
}

/// An actor on a `wss` relay whose bytes the test writes. Live reads.
async fn wss(message_pool: u64) -> Wss {
    let raw = Raw::bind().await;
    let front = Front::spawn(LEAF, raw.addr).await.unwrap();
    let mut spawn = Spawn {
        origin: "wss://relay.test".to_owned(),
        guard: Guard::default().with_roots(roots()),
        pool: Pool::new(POOL_BYTES, POOL_BYTES, message_pool),
        ..Spawn::at(front.addr)
    };
    spawn.limits.message_max = LARGEST;
    let mut run = spawn.start();
    let mut conn = raw.accept().await;
    conn.subscribe().await;
    let began = run.began().await;
    Wss {
        raw,
        _front: front,
        run,
        conn,
        began,
    }
}

/// An event whose live message has `len` bytes.
fn message_of(len: usize) -> (Event, Vec<u8>) {
    let around = live_event(&synthetic(1)[0]).len() - synthetic(1)[0].to_json().len();
    let event = sized_at(len - around, SYNTHETIC_BASE);
    let message = live_event(&event);
    assert_eq!(message.len(), len);
    (event, message)
}

/// The reading that began ended for `reason`.
#[track_caller]
fn ends(began: &Began, ended: &Ended, reason: Reason) {
    assert_eq!(ended.started_ms, began.started_ms);
    let End::Short { reason: why, .. } = ended.end else {
        panic!("a whole reading, want {reason:?}");
    };
    assert_eq!(why, reason);
}

/// A message of the largest size is read whole and one byte more is dropped, in one frame and in pieces with a ping between
/// them; what comes after it is heard, on the same connection, and the ping has its answer.
#[tokio::test(start_paused = true)]
async fn the_largest_message() {
    let next = &synthetic(1)[0];
    for len in [LARGEST - 1, LARGEST, LARGEST + 1] {
        for in_pieces in [false, true] {
            let mut wss = wss(POOL_BYTES).await;
            let (event, message) = message_of(len);
            if in_pieces {
                let (a, rest) = message.split_at(RESERVE / 2);
                let (b, c) = rest.split_at(RESERVE);
                wss.conn.send(&frame(false, 1, a)).await;
                wss.conn.send(&frame(true, 9, b"here?")).await;
                wss.conn.send(&frame(false, 0, b)).await;
                wss.conn.send(&frame(true, 0, c)).await;
            } else {
                wss.conn.send(&frame(true, 1, &message)).await;
            }
            wss.conn.send(&frame(true, 1, &live_event(next))).await;
            let is_read = len <= LARGEST;
            if is_read {
                assert_eq!(wss.run.copy().await.event(), &event, "{len} {in_pieces}");
            }
            assert_eq!(wss.run.copy().await.event(), next, "{len} {in_pieces}");
            if in_pieces {
                let answer = wss.conn.next().await.unwrap();
                assert_eq!(answer, Message::Pong(b"here?".as_slice().into()));
            }
            assert_eq!(wss.run.pool.in_use(PoolKind::Message), 0);
            let rest = wss.run.stop(Stop::Clean).await;
            let [Report::Ended(ended)] = rest.as_slice() else {
                panic!("{rest:?}");
            };
            assert_eq!((ended.end, ended.received), (End::Complete, 2));
            let dropped = ended.rejected.get("too_large").copied().unwrap_or(0);
            assert_eq!(dropped, u32::from(!is_read), "{len} {in_pieces}");
        }
    }
}

/// A payload that does not come to its end ends the reading: at once when the connection is cut, and after two pings with no
/// answer when it stands still. The next connection is read.
#[tokio::test(start_paused = true)]
async fn a_payload_with_no_end() {
    for stands_still in [false, true] {
        for len in [1_000, 600_000] {
            let Wss {
                raw,
                _front,
                mut run,
                mut conn,
                began,
            } = wss(POOL_BYTES).await;
            let mut bytes = header(true, 1, len);
            bytes.extend(&message_of(5_000).1[..400]);
            conn.send(&bytes).await;
            let from = run.now_ms();
            let held = stands_still.then_some(conn);
            let ended = run.ended().await;
            ends(&began, &ended, Reason::ConnectionLost);
            assert!(run.now_ms() - from <= 3 * 60_000, "{len} {stands_still}");
            assert!(ended.ended_ms <= from);
            let mut again = raw.accept().await;
            again.subscribe().await;
            assert_eq!(run.began().await.looks_at, LooksAt::Live);
            drop(held);
        }
    }
}

/// A large message has its room in memory before it is read. While there is none the socket waits, and a wait of more than
/// 10 s is time that no reading claims; then nothing is lost. What can never have room is dropped with its connection, and
/// so is a message whose first pieces hold the room that the last one needs.
#[tokio::test(start_paused = true)]
async fn memory_comes_before_the_message() {
    const POOL: u64 = 1_000;
    let small = &synthetic(1)[0];
    let mut wss_of = wss(POOL).await;
    let held = wss_of.run.pool.try_take(PoolKind::Message, POOL).unwrap();
    let (event, message) = message_of(RESERVE + 1);
    wss_of.conn.send(&frame(true, 1, &live_event(small))).await;
    assert_eq!(wss_of.run.copy().await.event(), small);
    wss_of.conn.send(&frame(true, 1, &message)).await;
    let from = wss_of.run.now_ms();
    let ended = wss_of.run.ended().await;
    ends(&wss_of.began, &ended, Reason::Paused);
    assert_eq!((ended.ended_ms, ended.received), (from, 1));
    assert_eq!(wss_of.run.pool.in_use(PoolKind::Message), POOL);
    sleep(Duration::from_secs(5)).await;
    drop(held);
    assert_eq!(wss_of.run.copy().await.event(), &event);
    assert_eq!(wss_of.run.pool.in_use(PoolKind::Message), 0);

    let (_, large) = message_of(RESERVE + 1_500);
    let (a, b) = large.split_at(RESERVE + 600);
    for frames in [
        vec![frame(true, 1, &large)],
        vec![frame(false, 1, a), frame(true, 0, b)],
    ] {
        let mut wss_of = wss(POOL).await;
        for f in frames {
            wss_of.conn.send(&f).await;
        }
        let ended = wss_of.run.ended().await;
        ends(&wss_of.began, &ended, Reason::BadEvents);
        turn().await;
        assert_eq!(wss_of.run.pool.in_use(PoolKind::Message), 0);
    }
}
