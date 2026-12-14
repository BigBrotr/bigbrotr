//! Property: on a `wss` socket, where `Limit` reads the frames above TLS, a live message above the message limit
//! (docs/spec/config.md#event-size) ends the live session with the message-limit gap, writes one `warn` line with the
//! cause `message_limit`, and costs no new connection, whatever the relay does with the message: one byte under or at
//! the limit is read whole, fragments pass the limit only together, a flood of such messages, a length the payload
//! never fills, a cut inside the payload, a stop of the actor while it skips the payload, an upgrade answer with bare
//! `\n` line ends. The message counts once and each of its bytes once: up to its first 128 B in the session it ends,
//! the rest in the session that runs when they arrive (docs/spec/collect.md#sessions, the cost of the session). The
//! third such live session within 1 h ends the socket. No relay byte becomes a mark of `Limit`. A socket that stops
//! delivering ends by the keepalive, two missed pongs (docs/spec/collect.md, "Keepalive"), so a lie in a frame header
//! costs bounded time. Source of truth: the bytes the test writes behind the TLS front of the tests (a TLS stack
//! apart from the dial's), framed here by RFC 6455, section 5.2; what the relay reads back on the same socket (the
//! pong, the close frame); the connections it accepts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod limit {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{EventId, Method};
    use bigbrotr_net::actor::{Report, SessionEnd, SessionOpen, Stop};
    use bigbrotr_replay::fixtures;
    use tokio::io::AsyncWriteExt;
    use tokio::time::Instant;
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
    /// The first bytes of a dropped message, which its first mark counts in the session it ends.
    const HEAD: u64 = 128;

    fn max() -> usize {
        limits().message_max
    }

    fn len(n: usize) -> u64 {
        u64::try_from(n).unwrap()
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
        start_on(false).await
    }

    /// `bare_lf`: the relay answers the upgrade with bare `\n` line ends.
    async fn start_on(bare_lf: bool) -> Wss {
        let raw = Raw::bind().await;
        let front = Front::spawn(tls::LEAF, raw.addr).await.unwrap();
        let mut run = spawn_wss(front.addr);
        let mut conn = if bare_lf {
            raw.accept_bare_lf().await
        } else {
            raw.accept().await
        };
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

    /// The actor dials again after a socket that ended: the live `REQ` gets its `EOSE`, and the recovery `REQ` of
    /// the gap that the socket left gets an empty answer. The live session that starts.
    async fn again(raw: &Raw, run: &mut Run) -> (Conn, SessionOpen) {
        let mut conn = raw.accept().await;
        conn.subscribe().await;
        let Some(Message::Text(req)) = conn.next().await else {
            panic!("want the recovery REQ");
        };
        assert!(req.starts_with(r#"["REQ","gap","#), "{req}");
        conn.send(&frame(true, 1, br#"["EOSE","gap"]"#)).await;
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        let live = run.open().await;
        assert_eq!(live.filter, r#"{"limit":0,"start":"eose"}"#);
        assert_eq!(run.end().await.session, gap.session);
        assert_eq!(conn.next().await, Some(Message::text(r#"["CLOSE","gap"]"#)));
        (conn, live)
    }

    fn copy_of(report: &Report) -> (EventId, Method, u64) {
        match report {
            Report::Copy { copy, .. } => (copy.event().id, copy.method(), copy.session().0),
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// The session `ended` ends at a dropped message with the gap, and the next live session starts at that instant
    /// on the same subscription.
    async fn resumed(run: &mut Run, ended: &SessionOpen, start: &str) -> (SessionEnd, SessionOpen) {
        let end = ended_with_gap(run, ended, start).await;
        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert_eq!(next.started_ms, end.ended_ms);
        (end, next)
    }

    async fn ended_with_gap(run: &mut Run, ended: &SessionOpen, start: &str) -> SessionEnd {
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
        end
    }

    /// The one session end of a clean stop.
    async fn stopped(run: Run) -> SessionEnd {
        let rest = run.stop(Stop::Clean).await;
        let [Report::SessionEnd(last)] = rest.as_slice() else {
            panic!("want one session end: {rest:?}");
        };
        assert_eq!(last.status, Status::Ok);
        last.clone()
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
    /// one gets the event after it, on the same socket. The first session counts the three messages, the two whole
    /// and the first 128 B of the dropped one; the next one the rest of its bytes and the event.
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
        for n in [max() - 1, max(), max() + 1] {
            conn.send(&frame(true, 1, &event_message(events[0].clone(), n)))
                .await;
        }
        let after = live_event(&events[1]);
        conn.send(&frame(true, 1, &after)).await;

        let (end, next) = resumed(&mut run, &open, "eose").await;
        let too_large = format!("too_large:{}", events[0].kind.0);
        assert_eq!(end.rejected, BTreeMap::from([(too_large, 2)]));
        assert_eq!(end.found, 0);
        assert_eq!(
            (end.messages, end.bytes),
            (3, len(max() - 1 + max()) + HEAD)
        );
        assert_eq!(
            copy_of(&run.next().await),
            (events[1].id, Method::Live, next.session.0)
        );
        one_connection(&run);
        assert_eq!(lines.take(), [interrupted(open.session.0, "message_limit")]);
        let last = stopped(run).await;
        assert_eq!(last.session, next.session);
        assert_eq!(
            (last.messages, last.bytes),
            (1, len(max() + 1 + after.len()) - HEAD)
        );
    }

    /// A message in three fragments, each under the limit and above it together, with a ping between two of them:
    /// the message is dropped, the ping gets its pong, and an event in three fragments under the limit after it is
    /// read whole, on the same socket. The session it ends counts the two fragments held when it passed the limit.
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

        let (end, next) = resumed(&mut run, &open, "eose").await;
        assert_eq!((end.messages, end.bytes), (1, len(2 * third)));
        assert_eq!(
            copy_of(&run.next().await),
            (events[1].id, Method::Live, next.session.0)
        );
        assert_eq!(conn.next().await, Some(Message::Pong("between".into())));
        one_connection(&run);
        let last = stopped(run).await;
        assert_eq!(
            (last.messages, last.bytes),
            (1, len(HUGE - 2 * third + small.len()))
        );
    }

    /// Ten events with a bad signature: the 1% rule ends the live session `violation` (docs/spec/collect.md#verification).
    async fn violate(run: &mut Run, conn: &mut Conn, live: &SessionOpen) {
        for mut e in fixtures::synthetic(10) {
            e.sig[0] ^= 1;
            conn.send(&frame(true, 1, &live_event(&e))).await;
        }
        let (_, end) = run.until_end().await;
        assert_eq!((end.session, end.status), (live.session, Status::Violation));
    }

    /// A dropped message between two violations keeps the violation ladder (docs/spec/collect.md#backoff): the wait
    /// after the second violation is the doubled one, 30 min, not the first 15 min again. Both waits are spread by at
    /// most a fifth (`retry::spread`).
    #[tokio::test(start_paused = true)]
    async fn drop_keeps_the_violation_ladder() {
        let Wss {
            raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        violate(&mut run, &mut conn, &open).await;
        let ended = Instant::now();
        let (mut conn, live) = again(&raw, &mut run).await;
        let first = Instant::now() - ended;
        assert!(
            (Duration::from_secs(720)..=Duration::from_secs(1_080)).contains(&first),
            "{first:?}"
        );
        let huge = event_message(fixtures::synthetic(1).remove(0), HUGE);
        conn.send(&frame(true, 1, &huge)).await;
        let (_, next) = resumed(&mut run, &live, "eose").await;
        violate(&mut run, &mut conn, &next).await;
        let ended = Instant::now();
        again(&raw, &mut run).await;
        let second = Instant::now() - ended;
        assert!(
            (Duration::from_secs(1_440)..=Duration::from_secs(2_160)).contains(&second),
            "{second:?}"
        );
    }

    /// Messages above the limit back to back. The first two end their live sessions and the next ones start at once on
    /// the same socket; the third within the hour ends the socket, and so does the next one within the hour, on the
    /// next socket. An hour after the first two, one is kept again. Each ends a live session with the gap and writes
    /// one warn line: a relay gets at most 2 such sessions an hour on one socket, and each more costs it a connection
    /// of the connection budget.
    #[tokio::test(start_paused = true)]
    async fn flood_of_messages_over_the_limit() {
        const FLOOD: usize = 8;
        let lines = Lines::default();
        let _guard = lines.install();
        let Wss {
            raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let events = fixtures::synthetic(FLOOD + 2);
        for e in &events[..FLOOD] {
            conn.send(&frame(true, 1, &event_message(e.clone(), HUGE)))
                .await;
        }
        conn.send(&frame(true, 1, &live_event(&events[FLOOD])))
            .await;

        let (_, first) = resumed(&mut run, &open, "eose").await;
        let (_, second) = resumed(&mut run, &first, "resume").await;
        let kept_at = Instant::now();
        // The third: the socket ends; the rest of the flood and the event after it go with it.
        ended_with_gap(&mut run, &second, "resume").await;
        let (mut conn, third) = again(&raw, &mut run).await;
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        ended_with_gap(&mut run, &third, "eose").await;
        let (mut conn, fourth) = again(&raw, &mut run).await;
        assert_eq!(run.metrics.connections_opened.get(), 3);

        // The relay answers the keepalive for an hour of the paused clock.
        while Instant::now() < kept_at + Duration::from_secs(3_600) {
            let Some(Message::Ping(p)) = conn.next().await else {
                panic!("want a ping");
            };
            conn.send(&frame(true, 0xA, &p)).await;
        }
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        conn.send(&frame(true, 1, &live_event(&events[FLOOD + 1])))
            .await;
        let (_, fifth) = resumed(&mut run, &fourth, "eose").await;
        assert_eq!(
            copy_of(&run.next().await),
            (events[FLOOD + 1].id, Method::Live, fifth.session.0)
        );
        assert_eq!(run.metrics.connections_opened.get(), 3);
        let want: Vec<Line> = [open, first, second, third, fourth]
            .iter()
            .map(|s| interrupted(s.session.0, "message_limit"))
            .collect();
        assert_eq!(lines.take(), want);
    }

    /// The end of a live session that the keepalive ends: interrupted with `missed_pongs`, at most two missed pongs
    /// after `open`, with no gap.
    async fn ended_by_keepalive(run: &mut Run, open: &SessionOpen, filter: &str) -> SessionEnd {
        let (before, end) = run.until_end().await;
        assert!(before.is_empty(), "{before:?}");
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert_eq!(end.filter, filter);
        assert!(end.ended_ms - open.started_ms <= KEEPALIVE_END_MS);
        end
    }

    /// A header whose length the payload never fills, then silence. After the first 128 B the message is dropped and
    /// the next live session starts; with fewer bytes its subscription is unknown, so no session holds the gap. Either
    /// way the socket ends by the keepalive, not later: every byte after the header, a pong too, is payload. The
    /// bytes read count: 128 B in the session the message ends, the rest in the session the socket ends; with no
    /// subscription known, all in the live session.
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
            let (stalled, end) = if sent >= 128 {
                want.push(interrupted(open.session.0, "message_limit"));
                let (end, next) = resumed(&mut run, &open, "eose").await;
                assert_eq!((end.messages, end.bytes), (1, HEAD));
                let end =
                    ended_by_keepalive(&mut run, &next, r#"{"limit":0,"start":"resume"}"#).await;
                assert_eq!((end.messages, end.bytes), (0, len(sent) - HEAD));
                (next, end)
            } else {
                let end =
                    ended_by_keepalive(&mut run, &open, r#"{"limit":0,"start":"eose"}"#).await;
                assert_eq!((end.messages, end.bytes), (0, len(sent)));
                (open, end)
            };
            assert_eq!(end.session, stalled.session);
            want.push(interrupted(stalled.session.0, "missed_pongs"));
            assert_eq!(lines.take(), want, "{sent} B sent");
            one_connection(&run);
        }
    }

    /// The relay ends the TCP socket inside the payload: the TLS front closes the TLS stream. The live session reads
    /// to the cut and ends interrupted, with the bytes it read; a cut before the first 128 B names no gap. The actor
    /// dials again, as after any lost socket.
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
            conn.send(&header(true, 1, len(HUGE))).await;
            conn.send(&huge[..sent]).await;
            drop(conn);
            let (cut, bytes) = if sent >= 128 {
                (resumed(&mut run, &open, "eose").await.1, len(sent) - HEAD)
            } else {
                (open, len(sent))
            };
            let (before, end) = run.until_end().await;
            assert!(before.is_empty(), "{before:?}");
            assert_eq!(
                (end.session, end.status),
                (cut.session, Status::Interrupted)
            );
            assert!(!end.filter.contains("gap"), "{sent} B sent: {}", end.filter);
            assert_eq!((end.messages, end.bytes), (0, bytes));
            let mut again = raw.accept().await;
            again.subscribe().await;
            assert_eq!(run.metrics.connections_opened.get(), 2);
        }
    }

    /// The actor stops while it skips the payload of a message whose bytes keep coming: the stop is served at once,
    /// the live session ends `ok` with the bytes read, and the relay reads the `CLOSE` and the close frame of the
    /// actor.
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
        let (_, next) = resumed(&mut run, &open, "eose").await;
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
        assert_eq!(last.messages, 0);
        assert!(last.bytes >= 1_000 - HEAD, "{}", last.bytes);
        assert_eq!(
            conn.next().await,
            Some(Message::text(r#"["CLOSE","live"]"#))
        );
        assert!(matches!(conn.next().await, Some(Message::Close(_))));
    }

    /// The other hostile frames keep their old path: a message above the limit that is no `EVENT` ends the socket,
    /// each session with the gap; the live session counts it once.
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
        let end = ended_with_gap(&mut run, &open, "eose").await;
        assert_eq!(end.messages, 1);
        assert!((HEAD..=len(notice.len())).contains(&end.bytes));
        let mut again = raw.accept().await;
        again.subscribe().await;
        assert_eq!(run.metrics.connections_opened.get(), 2);
    }

    /// A relay that answers the upgrade with bare `\n` line ends, which tungstenite takes: the message limit holds as
    /// after a `\r\n` answer (the defect of #1230 came back with a parser of our own that waited for `\r\n\r\n`).
    #[tokio::test(start_paused = true)]
    async fn bare_lf_answer() {
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start_on(true).await;
        let events = fixtures::synthetic(2);
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        conn.send(&frame(true, 1, &live_event(&events[1]))).await;
        let (_, next) = resumed(&mut run, &open, "eose").await;
        assert_eq!(
            copy_of(&run.next().await),
            (events[1].id, Method::Live, next.session.0)
        );
        one_connection(&run);
    }

    /// The attack of the review of #1245: after a bare-`\n` answer, a ping whose payload holds `\r\n\r\n` and the
    /// header of a frame above the limit. A parser that ended the answer at `\r\n\r\n` read frames inside the ping,
    /// put its mark in the pong and dropped the bytes after the ping. Here the pong carries the ping payload as sent,
    /// no byte of `Limit`, and the event after the ping is a copy of the same live session.
    #[tokio::test(start_paused = true)]
    async fn ping_like_the_end_of_the_answer() {
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start_on(true).await;
        let mut payload = b"\r\n\r\n".to_vec();
        payload.extend(header(true, 1, len(max() + 1)));
        payload.resize(125, b'x');
        conn.send(&frame(true, 9, &payload)).await;
        let event = fixtures::synthetic(1).remove(0);
        conn.send(&frame(true, 1, &live_event(&event))).await;
        assert_eq!(
            copy_of(&run.next().await),
            (event.id, Method::Live, open.session.0)
        );
        assert_eq!(conn.next().await, Some(Message::Pong(payload.into())));
        let last = stopped(run).await;
        assert_eq!(last.session, open.session);
        assert!(!last.filter.contains("gap"));
    }

    /// Binary messages of the relay, also ones shaped like the marks of an older design (16 B and `["EVENT","live",`)
    /// and empty ones like a mark of `Limit`: none ends a session or reaches the actor, and the event after them is a
    /// copy of the same live session.
    #[tokio::test(start_paused = true)]
    async fn binary_messages_are_no_marks() {
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        let mut forged = vec![0; 16];
        forged.extend_from_slice(br#"["EVENT","live","#);
        for _ in 0..200 {
            conn.send(&frame(true, 2, &forged)).await;
            conn.send(&frame(true, 2, b"")).await;
        }
        let event = fixtures::synthetic(1).remove(0);
        conn.send(&frame(true, 1, &live_event(&event))).await;
        assert_eq!(
            copy_of(&run.next().await),
            (event.id, Method::Live, open.session.0)
        );
        let last = stopped(run).await;
        assert_eq!(last.session, open.session);
        assert!(!last.filter.contains("gap"));
    }
}
