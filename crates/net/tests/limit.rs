//! Property: on a `wss` socket, where `Limit` reads the frames above TLS, a live message above the message limit
//! (docs/spec/config.md#event-size) ends the live session with the message-limit gap, writes one `warn` line with the
//! cause `message_limit`, and costs no new connection, whatever the relay does with the message: one byte under or at
//! the limit is read whole, fragments pass the limit only together, a flood of such messages, a length the payload
//! never fills, a cut inside the payload, a stop of the actor while it skips the payload. A socket that stops
//! delivering ends by the keepalive, two missed pongs (docs/spec/collect.md, "Keepalive"), so a lie in a frame header
//! costs bounded time. Source of truth: the bytes the test writes behind the TLS front of the tests (a TLS stack
//! apart from the dial's), framed here by RFC 6455, section 5.2; what the relay reads back on the same socket (the
//! pong, the close frame); the connections it accepts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod limit {
    use std::collections::BTreeMap;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{EventId, Method};
    use bigbrotr_net::actor::{Report, SessionOpen, Stop};
    use bigbrotr_replay::fixtures;
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::tungstenite::Message;
    use tracing::Level;

    use crate::common::actor::{Run, limits, spawn_wss};
    use crate::common::log::{Line, Lines};
    use crate::common::raw::{Conn, Raw, event_message, frame, header, live_event};
    use crate::common::tls::{self, Front};

    /// The keepalive of docs/spec/collect.md: a ping every 60 s, and the second missed pong closes the socket.
    const KEEPALIVE_END_MS: i64 = 3 * 60_000;
    /// A message above the message limit of the start values: the size that wss://relay.ditto.pub sent live (#1230).
    const HUGE: usize = 600_000;

    fn max() -> usize {
        limits().message_max
    }

    /// An actor on a `wss` relay whose bytes the test writes, with its live session open.
    struct Wss {
        raw: Raw,
        _front: Front,
        run: Run,
        conn: Conn,
        open: SessionOpen,
    }

    async fn start() -> Wss {
        let raw = Raw::bind().await;
        let front = Front::spawn(tls::LEAF, raw.addr).await.unwrap();
        let mut run = spawn_wss(front.addr);
        let mut conn = raw.accept().await;
        conn.subscribe().await;
        let open = run.open().await;
        assert_eq!(open.filter, r#"{"limit":0,"start":"eose"}"#);
        Wss {
            raw,
            _front: front,
            run,
            conn,
            open,
        }
    }

    fn copy_of(report: &Report) -> (EventId, Method, u64) {
        match report {
            Report::Copy { copy, .. } => (copy.event().id, copy.method(), copy.session().0),
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// The session `ended` ends at a dropped message with the gap, and the next live session starts at that instant
    /// on the same subscription.
    async fn resumed(run: &mut Run, ended: &SessionOpen, start: &str) -> SessionOpen {
        let (before, end) = run.until_end().await;
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            (end.session, end.status),
            (ended.session, Status::Interrupted)
        );
        assert_eq!(
            end.filter,
            format!(r#"{{"limit":0,"start":"{start}","gap":"message_limit"}}"#)
        );
        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert_eq!(next.started_ms, end.ended_ms);
        next
    }

    fn interrupted(session: u64, cause: &str) -> Line {
        Line {
            level: Level::WARN,
            message: "live session interrupted".to_owned(),
            fields: [
                ("relay", "7".to_owned()),
                ("session", session.to_string()),
                ("cause", cause.to_owned()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
        }
    }

    /// One connection, by the counter of the host budget.
    fn one_connection(run: &Run) {
        assert_eq!(run.metrics.connections_opened.get(), 1);
    }

    /// A message one byte under the limit and one at it are read whole: their events, above `max_event_size`, are
    /// `too_large` rejects of the live session. One byte over is dropped: the session ends with the gap, and the next
    /// one gets the event after it, on the same socket.
    #[tokio::test(start_paused = true)]
    async fn edges_of_the_limit() {
        let lines = Lines::default();
        let _guard = lines.install();
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let events = fixtures::synthetic(2);
        for len in [max() - 1, max(), max() + 1] {
            conn.send(&frame(true, 1, &event_message(events[0].clone(), len)))
                .await;
        }
        conn.send(&frame(true, 1, &live_event(&events[1]))).await;

        let (before, end) = run.until_end().await;
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert_eq!(
            end.filter,
            r#"{"limit":0,"start":"eose","gap":"message_limit"}"#
        );
        let too_large = format!("too_large:{}", events[0].kind.0);
        assert_eq!(end.rejected, BTreeMap::from([(too_large, 2)]));
        assert_eq!(end.found, 0);
        let next = run.open().await;
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert_eq!(next.started_ms, end.ended_ms);
        assert_eq!(
            copy_of(&run.next().await),
            (events[1].id, Method::Live, next.session.0)
        );
        one_connection(&run);
        assert_eq!(lines.take(), [interrupted(open.session.0, "message_limit")]);
    }

    /// A message in three fragments, each under the limit and above it together, with a ping between two of them:
    /// the message is dropped, the ping gets its pong, and an event in three fragments under the limit after it is
    /// read whole, on the same socket.
    #[tokio::test(start_paused = true)]
    async fn fragments_over_the_limit_together() {
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let events = fixtures::synthetic(2);
        let huge = event_message(events[0].clone(), HUGE);
        let third = HUGE / 3;
        assert!(2 * third <= max() && third < max());
        conn.send(&frame(false, 1, &huge[..third])).await;
        conn.send(&frame(true, 9, b"between")).await;
        conn.send(&frame(false, 0, &huge[third..2 * third])).await;
        conn.send(&frame(true, 0, &huge[2 * third..])).await;
        let small = live_event(&events[1]);
        let (a, rest) = small.split_at(small.len() / 3);
        let (b, c) = rest.split_at(rest.len() / 2);
        conn.send(&frame(false, 1, a)).await;
        conn.send(&frame(false, 0, b)).await;
        conn.send(&frame(true, 0, c)).await;

        let next = resumed(&mut run, &open, "eose").await;
        assert_eq!(
            copy_of(&run.next().await),
            (events[1].id, Method::Live, next.session.0)
        );
        assert_eq!(conn.next().await, Some(Message::Pong("between".into())));
        one_connection(&run);
    }

    /// Messages above the limit back to back: each ends a live session with the gap and starts the next, the event
    /// after them is read, and the socket, its one `REQ` and its subscription stay. The bytes are never held
    /// (`limit::tests::flood_holds_no_dropped_byte` measures that under `Limit`).
    #[tokio::test(start_paused = true)]
    async fn flood_of_messages_over_the_limit() {
        const FLOOD: usize = 8;
        let lines = Lines::default();
        let _guard = lines.install();
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let events = fixtures::synthetic(FLOOD + 1);
        for e in &events[..FLOOD] {
            conn.send(&frame(true, 1, &event_message(e.clone(), HUGE)))
                .await;
        }
        conn.send(&frame(true, 1, &live_event(&events[FLOOD])))
            .await;

        let mut ended = Vec::new();
        let mut session = resumed(&mut run, &open, "eose").await;
        ended.push(open.session.0);
        for _ in 1..FLOOD {
            ended.push(session.session.0);
            session = resumed(&mut run, &session, "resume").await;
        }
        assert_eq!(
            copy_of(&run.next().await),
            (events[FLOOD].id, Method::Live, session.session.0)
        );
        one_connection(&run);
        let want: Vec<Line> = ended
            .iter()
            .map(|&s| interrupted(s, "message_limit"))
            .collect();
        assert_eq!(lines.take(), want);
    }

    /// The end of a live session that the keepalive ends: interrupted with `missed_pongs`, at most two missed pongs
    /// after `open`, with no gap.
    async fn ended_by_keepalive(run: &mut Run, open: &SessionOpen, filter: &str) {
        let (before, end) = run.until_end().await;
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert_eq!(end.filter, filter);
        assert!(end.ended_ms - open.started_ms <= KEEPALIVE_END_MS);
    }

    /// A header whose length the payload never fills, then silence. After the first 128 B the message is dropped and
    /// the next live session starts; with fewer bytes its subscription is unknown, so no session holds the gap. Either
    /// way the socket ends by the keepalive, not later: every byte after the header, a pong too, is payload.
    #[tokio::test(start_paused = true)]
    async fn length_never_filled_ends_by_the_keepalive() {
        for sent in [200, 10] {
            let lines = Lines::default();
            let _guard = lines.install();
            let Wss {
                raw: _raw,
                mut run,
                mut conn,
                open,
                _front,
            } = start().await;
            let huge = event_message(fixtures::synthetic(1).remove(0), HUGE);
            conn.send(&header(true, 1, 1 << 62)).await;
            conn.send(&huge[..sent]).await;
            let mut want = Vec::new();
            let stalled = if sent >= 128 {
                want.push(interrupted(open.session.0, "message_limit"));
                let next = resumed(&mut run, &open, "eose").await;
                ended_by_keepalive(&mut run, &next, r#"{"limit":0,"start":"resume"}"#).await;
                next
            } else {
                ended_by_keepalive(&mut run, &open, r#"{"limit":0,"start":"eose"}"#).await;
                open
            };
            want.push(interrupted(stalled.session.0, "missed_pongs"));
            assert_eq!(lines.take(), want, "{sent} B sent");
            one_connection(&run);
        }
    }

    /// The relay ends the TCP socket inside the payload: the TLS front closes the TLS stream. The live session reads
    /// to the cut and ends interrupted; a cut before the first 128 B names no gap. The actor dials again, as after any
    /// lost socket.
    #[tokio::test(start_paused = true)]
    async fn cut_inside_the_payload() {
        for sent in [300_000, 10] {
            let Wss {
                raw,
                mut run,
                mut conn,
                open,
                _front,
            } = start().await;
            let huge = event_message(fixtures::synthetic(1).remove(0), HUGE);
            conn.send(&header(true, 1, u64::try_from(HUGE).unwrap()))
                .await;
            conn.send(&huge[..sent]).await;
            drop(conn);
            let cut = if sent >= 128 {
                resumed(&mut run, &open, "eose").await
            } else {
                open
            };
            let (before, end) = run.until_end().await;
            assert!(before.is_empty(), "{before:?}");
            assert_eq!(
                (end.session, end.status),
                (cut.session, Status::Interrupted)
            );
            assert!(!end.filter.contains("gap"), "{sent} B sent: {}", end.filter);
            let mut again = raw.accept().await;
            again.subscribe().await;
            assert_eq!(run.metrics.connections_opened.get(), 2);
        }
    }

    /// The actor stops while it skips the payload of a message whose bytes keep coming: the stop is served at once,
    /// the live session ends `ok`, and the relay reads the `CLOSE` and the close frame of the actor.
    #[tokio::test(start_paused = true)]
    async fn stop_while_skipping_the_payload() {
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let huge = event_message(fixtures::synthetic(1).remove(0), HUGE);
        conn.send(&header(true, 1, 1 << 40)).await;
        conn.send(&huge[..1_000]).await;
        let next = resumed(&mut run, &open, "eose").await;
        let chunk = vec![b'x'; 64 * 1024];
        let rest = tokio::select! {
            rest = run.stop(Stop::Clean) => rest,
            () = async {
                while conn.write.write_all(&chunk).await.is_ok() {}
            } => panic!("the relay could not write: the actor closed with no stop"),
        };
        let [Report::SessionEnd(last)] = rest.as_slice() else {
            panic!("want one session end: {rest:?}");
        };
        assert_eq!((last.session, last.status), (next.session, Status::Ok));
        assert!(!last.filter.contains("gap"));
        assert_eq!(
            conn.next().await,
            Some(Message::text(r#"["CLOSE","live"]"#))
        );
        assert!(matches!(conn.next().await, Some(Message::Close(_))));
    }

    /// The other hostile frames keep their old path: a message above the limit that is no `EVENT` ends the socket,
    /// each session with the gap.
    #[tokio::test(start_paused = true)]
    async fn message_over_the_limit_that_is_no_event() {
        let Wss {
            raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let mut notice = br#"["NOTICE",""#.to_vec();
        notice.resize(HUGE, b'x');
        notice.extend_from_slice(br#""]"#);
        conn.send(&frame(true, 1, &notice)).await;
        let (before, end) = run.until_end().await;
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert_eq!(
            end.filter,
            r#"{"limit":0,"start":"eose","gap":"message_limit"}"#
        );
        let mut again = raw.accept().await;
        again.subscribe().await;
        assert_eq!(run.metrics.connections_opened.get(), 2);
    }
}
