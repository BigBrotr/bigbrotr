//! Property: on a `wss` socket, where `Limit` reads the frames above TLS, a live message above the message limit
//! (docs/spec/config.md#event-size) ends the live session with the message-limit gap, writes one `warn` line with the
//! cause `message_limit`, and costs no new connection, whatever the relay does with the message: one byte under or at
//! the limit is read whole, fragments pass the limit only together, a flood of such messages, a length the payload
//! never fills, a cut inside the payload, a stop of the actor while it skips the payload, an upgrade answer with bare
//! `\n` line ends. The message counts once and each of its bytes once: up to its first 128 B in the session it ends,
//! the rest in the session that runs when they arrive (docs/spec/collect.md#sessions, the cost of the session). From
//! the third such message within 1 h, to the millisecond, the running live session holds the gap and reads on: the
//! socket stays. A recovery `req` or an early answer that holds the gap keeps it when the socket ends. No relay byte
//! becomes a mark of `Limit`. A socket that stops delivering ends by the keepalive, two missed pongs
//! (docs/spec/collect.md, "Keepalive"), so a lie in a frame header costs bounded time.
//! Source of truth: the bytes the test writes behind the TLS front of the tests (a TLS stack apart from the dial's),
//! framed here by RFC 6455, section 5.2; what the relay reads back on the same socket (the pong, the close frame);
//! the connections it accepts; the paused clock of the test.
//!
//! Property: a live text message above the socket reserve of 128 KiB takes the rest from the message pool at its
//! frame header, before its payload is read (docs/spec/flow.md#permits, item 5); with the pool empty the socket is not
//! read, and the pause limit counts the wait. Source of truth: the bytes of the pool that the test holds, the paused
//! clock, and the connections the relay accepts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod limit {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, EventId, Method, SessionId, Window};
    use bigbrotr_net::actor::{Limits, Report, SessionEnd, SessionOpen, Stop};
    use bigbrotr_net::addr::Clock;
    use bigbrotr_replay::fixtures;
    use tokio::io::AsyncWriteExt;
    use tokio::time::Instant;
    use tokio_tungstenite::tungstenite::Message;
    use tracing::Level;

    use crate::common::actor::{
        Counter, POOL_BYTES, Run, hold_clock, limits, spawn_with, spawn_wss, turn,
    };
    use crate::common::log::{Line, Lines};
    use crate::common::raw::{Conn, Raw, event_message, frame, header, live_event};
    use crate::common::tls::{self, Front};

    /// The keepalive of docs/spec/collect.md: a ping every 60 s, and the second missed pong closes the socket.
    const KEEPALIVE_END_MS: i64 = 3 * 60_000;
    const PING_EVERY: Duration = Duration::from_secs(60);
    /// A message above the message limit of the start values: the size that wss://relay.ditto.pub sent live (#1230).
    const HUGE: usize = 600_000;
    /// The first bytes of a dropped message, which its first mark counts in the session it ends.
    const HEAD: u64 = 128;
    /// The bytes of `["EOSE","live"]` (`Conn::subscribe`), which starts the first live session and counts in it.
    const EOSE: u64 = 15;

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
        start_on(false, limits()).await
    }

    /// `bare_lf`: the relay answers the upgrade with bare `\n` line ends. `limits`: the limits of the actor.
    async fn start_on(bare_lf: bool, limits: Limits) -> Wss {
        let raw = Raw::bind().await;
        let front = Front::spawn(tls::LEAF, raw.addr).await.unwrap();
        let mut run = spawn_wss(front.addr, limits);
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
        let _clock = hold_clock();
        let end = ended_with_gap(run, ended, start).await;
        let next = run.open().await;
        assert_eq!(next.method, Method::Live);
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        assert_eq!(next.started_ms, end.ended_ms);
        (end, next)
    }

    /// The clock is held: the message is on its way, and it takes no time of the actor.
    async fn ended_with_gap(run: &mut Run, ended: &SessionOpen, start: &str) -> SessionEnd {
        let _clock = hold_clock();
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
            level: Level::DEBUG,
            message: "live session interrupted".to_owned(),
            fields: [
                ("relay_id", "7".to_owned()),
                ("session", session.to_string()),
                ("cause", cause.to_owned()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
        }
    }

    /// The next ping of the actor and the answer of the relay, with the clock held by the caller. The pong to a ping of
    /// the relay behind the answer says that the actor has read the answer.
    async fn keepalive(conn: &mut Conn) {
        let Some(Message::Ping(p)) = conn.next().await else {
            panic!("want a ping");
        };
        conn.send(&frame(true, 0xA, &p)).await;
        conn.send(&frame(true, 9, b"read")).await;
        assert_eq!(conn.next().await, Some(Message::Pong("read".into())));
    }

    /// One connection, by the counter of the host budget.
    fn one_connection(run: &Run) {
        assert_eq!(run.metrics.connections_opened.get(), 1);
    }

    /// A message one byte under the limit and one at it are read whole: their events, above `max_event_size`, are
    /// `too_large` rejects of the live session. One byte over is dropped: the session ends with the gap, and the next
    /// one gets the event after it, on the same socket. The first session counts the `EOSE`, the two whole messages and
    /// the first 128 B of the dropped one; the next one the rest of its bytes and the event.
    #[tokio::test(start_paused = true)]
    async fn edges_of_the_limit() {
        let lines = Lines::start();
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
            (1 + 3, EOSE + len(max() - 1 + max()) + HEAD)
        );
        assert_eq!(
            copy_of(&run.held().await),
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
        assert_eq!((end.messages, end.bytes), (1 + 1, EOSE + len(2 * third)));
        assert_eq!(
            copy_of(&run.held().await),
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
        let _clock = hold_clock();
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

    /// Messages above the limit back to back, then an event. The first two end their live sessions and the next ones
    /// start at once; from the third within the hour the running live session holds the gap and reads on, so the
    /// event after the flood is its copy. An hour after the first two, one more ends the live session again. All on
    /// one socket: a relay gets at most 2 such session ends an hour, and no such message costs a connection. The
    /// session that held the flood counts each of its messages once and each of their bytes once.
    #[tokio::test(start_paused = true)]
    async fn flood_of_messages_over_the_limit() {
        const FLOOD: usize = 8;
        let _clock = hold_clock();
        let lines = Lines::start();
        let Wss {
            raw: _raw,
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
        let after = live_event(&events[FLOOD]);
        conn.send(&frame(true, 1, &after)).await;

        let (_, first) = resumed(&mut run, &open, "eose").await;
        let (_, second) = resumed(&mut run, &first, "resume").await;
        let kept_at = Instant::now();
        // The third and the ones after it: the same session, which holds the gap, reads the event.
        assert_eq!(
            copy_of(&run.held().await),
            (events[FLOOD].id, Method::Live, second.session.0)
        );

        // The relay answers the keepalive for an hour.
        for _ in 0..60 {
            tokio::time::advance(PING_EVERY).await;
            keepalive(&mut conn).await;
        }
        assert_eq!(Instant::now() - kept_at, Duration::from_secs(3_600));
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        conn.send(&frame(true, 1, &live_event(&events[FLOOD + 1])))
            .await;
        let (held, third) = resumed(&mut run, &second, "resume").await;
        // The rest of the second message, the 6 after it whole, the event, and the first 128 B of the last one.
        assert_eq!(
            (held.messages, held.bytes),
            (len(FLOOD), len((FLOOD - 1) * HUGE + after.len()))
        );
        assert_eq!(
            copy_of(&run.held().await),
            (events[FLOOD + 1].id, Method::Live, third.session.0)
        );
        one_connection(&run);
        let want: Vec<Line> = [open, first, second]
            .iter()
            .map(|s| interrupted(s.session.0, "message_limit"))
            .collect();
        assert_eq!(lines.take(), want);
    }

    /// The limits of the smallest `max_event_size` (docs/spec/config.md): a message above the limit is one small
    /// write, which the actor reads in a few turns of the runtime.
    fn smallest() -> Limits {
        Limits::start(1024)
    }

    /// The next two reports with the clock held: the end of `live` with the gap, and the live session that resumes.
    async fn resumed_held(run: &mut Run, live: &SessionOpen) -> SessionOpen {
        let Report::SessionEnd(end) = run.held().await else {
            panic!("want the end of the live session");
        };
        assert_eq!(
            (end.session, end.status),
            (live.session, Status::Interrupted)
        );
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        let Report::SessionOpen(next) = run.held().await else {
            panic!("want the live session that resumes");
        };
        assert_eq!(next.filter, r#"{"limit":0,"start":"resume"}"#);
        next
    }

    /// "In the last hour" of the bound, to the millisecond. Two messages above the limit end their live sessions at
    /// the instant `t`. One at `t` + 1 h - 1 ms is the third within the hour: the running live session holds the gap
    /// and reads the event after it. One at `t` + 1 h is the first of the next hour: it ends the live session. The
    /// clock is held while the actor reads (`Run::held`).
    #[tokio::test(start_paused = true)]
    async fn bound_counts_the_hour_to_the_millisecond() {
        const HOUR: Duration = Duration::from_secs(3_600);
        const MS: Duration = Duration::from_millis(1);
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start_on(false, smallest()).await;
        let events = fixtures::synthetic(3);
        let over = frame(
            true,
            1,
            &event_message(events[0].clone(), smallest().message_max + 1),
        );
        let t = Instant::now();
        conn.send(&over).await;
        let first = resumed_held(&mut run, &open).await;
        conn.send(&over).await;
        let second = resumed_held(&mut run, &first).await;
        assert_eq!(Instant::now(), t);

        tokio::time::advance(HOUR - MS).await;
        conn.send(&over).await;
        conn.send(&frame(true, 1, &live_event(&events[1]))).await;
        assert_eq!(
            copy_of(&run.held().await),
            (events[1].id, Method::Live, second.session.0)
        );
        assert_eq!(Instant::now() - t, HOUR - MS);

        tokio::time::advance(MS).await;
        conn.send(&over).await;
        conn.send(&frame(true, 1, &live_event(&events[2]))).await;
        let third = resumed_held(&mut run, &second).await;
        assert_eq!(
            copy_of(&run.held().await),
            (events[2].id, Method::Live, third.session.0)
        );
        assert_eq!(Instant::now() - t, HOUR);
        one_connection(&run);
    }

    /// The recovery `req` and the early answer to the live `REQ` hold the gap of a message above the limit and read
    /// on. When the relay then cuts the socket, each ends `interrupted` and still names the gap: the cut names no
    /// gap, and it takes none away.
    #[tokio::test(start_paused = true)]
    async fn held_gap_survives_a_cut() {
        let Wss {
            raw,
            mut run,
            conn,
            open,
            _front,
        } = start_on(false, smallest()).await;
        drop(conn);
        assert_eq!(run.end().await.session, open.session);

        // The next socket: the live `REQ` gets no `EOSE`, so a message of `live` belongs to the early answer.
        let mut conn = raw.accept().await;
        let _clock = hold_clock();
        for sub in ["live", "gap"] {
            let Some(Message::Text(req)) = conn.next().await else {
                panic!("want the REQ of {sub}");
            };
            assert!(req.starts_with(&format!(r#"["REQ","{sub}","#)), "{req}");
        }
        let gap = run.open().await;
        assert_eq!(gap.method, Method::Req);
        for sub in ["gap", "live"] {
            let mut over = format!(r#"["EVENT","{sub}",{{"content":""#).into_bytes();
            over.resize(smallest().message_max + 1, b'x');
            conn.send(&frame(true, 1, &over)).await;
        }
        let early = run.open().await;
        assert_eq!(early.method, Method::Req);
        drop(conn);
        for held in [early, gap] {
            let end = run.end().await;
            assert_eq!(
                (end.session, end.status),
                (held.session, Status::Interrupted)
            );
            assert!(
                end.filter.ends_with(r#","gap":"message_limit"}"#),
                "{}",
                end.filter
            );
            assert_eq!(end.messages, 1);
        }
    }

    /// The relay of #1230, faster: for an hour and a minute, a message above the limit every 10 s, each followed by an
    /// event, and a pong for each ping. In any hour at most 2 live sessions end at such a message, so the session rows
    /// stay bounded; the socket stays, every event is a copy of the live session that runs when it comes, and the live
    /// sessions count each message once and each byte once. The source of truth is the bytes the relay sent.
    #[tokio::test(start_paused = true)]
    async fn message_over_the_limit_every_ten_seconds() {
        const EVERY: Duration = Duration::from_secs(10);
        const HOUR_MS: i64 = 3_600_000;
        let _clock = hold_clock();
        let lines = Lines::start();
        let Wss {
            raw: _raw,
            mut run,
            mut conn,
            open,
            _front,
        } = start().await;
        // One each 10 s from 0 s to 3,660 s: past the hour after the first two.
        let events = fixtures::synthetic(367);
        let mut bytes = 0;
        let mut seen = Vec::new();
        for (sent, e) in events.iter().enumerate() {
            if sent > 0 {
                tokio::time::advance(EVERY).await;
                if sent % 6 == 0 {
                    keepalive(&mut conn).await;
                }
            }
            let event = live_event(e);
            conn.send(&frame(true, 1, &event_message(e.clone(), HUGE)))
                .await;
            conn.send(&frame(true, 1, &event)).await;
            bytes += HUGE + event.len();
            // Every message is read at the instant it comes.
            loop {
                seen.push(run.next().await);
                if matches!(seen.last(), Some(Report::Copy { .. })) {
                    break;
                }
            }
        }
        one_connection(&run);
        seen.extend(run.stop(Stop::Clean).await);

        let mut live = open.session;
        let mut got = Vec::new();
        let mut gap_ends = Vec::new();
        let mut warned = vec![interrupted(open.session.0, "message_limit")];
        let (mut messages, mut counted) = (0, 0);
        for r in &seen {
            match r {
                Report::Copy { copy, .. } => {
                    assert_eq!((copy.method(), copy.session()), (Method::Live, live));
                    got.push(copy.event().id);
                }
                Report::SessionOpen(o) => {
                    assert_eq!(o.filter, r#"{"limit":0,"start":"resume"}"#);
                    live = o.session;
                    warned.push(interrupted(live.0, "message_limit"));
                }
                Report::SessionEnd(e) => {
                    if e.status == Status::Interrupted {
                        assert!(
                            e.filter.ends_with(r#""gap":"message_limit"}"#),
                            "{}",
                            e.filter
                        );
                        gap_ends.push(e.ended_ms);
                    } else {
                        assert_eq!((e.session, e.status), (live, Status::Ok));
                    }
                    messages += e.messages;
                    counted += e.bytes;
                }
                other => panic!("want sessions and copies, got {other:?}"),
            }
        }
        assert_eq!(got, events.iter().map(|e| e.id).collect::<Vec<_>>());
        // Two at the start and two an hour later; never a third within an hour of the first of two.
        assert_eq!(gap_ends.len(), 4, "{gap_ends:?}");
        assert!(
            gap_ends.windows(3).all(|w| w[2] - w[0] >= HOUR_MS),
            "{gap_ends:?}"
        );
        assert_eq!(
            (messages, counted),
            (1 + len(2 * events.len()), EOSE + len(bytes))
        );
        warned.pop();
        assert_eq!(lines.take(), warned);
    }

    /// The live `REQ` gets no `EOSE`; 31 s later, past the 30 s wait (docs/spec/collect.md#live), a message above the
    /// limit comes, then an event. The message starts the live session (`"first_event"`) and ends it at once with the
    /// gap: a row `[t, t)` that claims no arrival time and holds the message, its first 128 B and the gap. The next
    /// session starts at the same instant on the same socket and gets the event. This is one of the 2 such ends of
    /// the hour.
    #[tokio::test(start_paused = true)]
    async fn message_over_the_limit_after_the_eose_wait() {
        let lines = Lines::start();
        let raw = Raw::bind().await;
        let _front = Front::spawn(tls::LEAF, raw.addr).await.unwrap();
        let mut run = spawn_wss(_front.addr, limits());
        let mut conn = raw.accept().await;
        let Some(Message::Text(req)) = conn.next().await else {
            panic!("want the live REQ");
        };
        assert!(req.starts_with(r#"["REQ","live","#), "{req}");
        tokio::time::advance(Duration::from_secs(31)).await;
        let events = fixtures::synthetic(2);
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        let after = live_event(&events[1]);
        conn.send(&frame(true, 1, &after)).await;

        let Report::SessionOpen(open) = run.held().await else {
            panic!("want the live session that the message starts");
        };
        assert_eq!(open.filter, r#"{"limit":0,"start":"first_event"}"#);
        let (end, next) = resumed(&mut run, &open, "first_event").await;
        assert_eq!(
            (end.started_ms, end.ended_ms),
            (open.started_ms, open.started_ms)
        );
        assert_eq!((end.messages, end.bytes), (1, HEAD));
        assert_eq!(
            copy_of(&run.held().await),
            (events[1].id, Method::Live, next.session.0)
        );
        one_connection(&run);
        assert_eq!(lines.take(), [interrupted(open.session.0, "message_limit")]);
        let last = stopped(run).await;
        assert_eq!(
            (last.messages, last.bytes),
            (1, len(HUGE + after.len()) - HEAD)
        );
    }

    /// A live message above the limit before the `EOSE` is an answer of the relay to the live `REQ`: it opens the
    /// early `req` session, so a rate `NOTICE` after it refuses nothing (docs/spec/collect.md#backoff, rule 5). At
    /// the `EOSE` the live session starts, and no pause runs. Source of truth: the bytes the test writes.
    #[tokio::test(start_paused = true)]
    async fn notice_after_a_message_over_the_limit() {
        let raw = Raw::bind().await;
        let _front = Front::spawn(tls::LEAF, raw.addr).await.unwrap();
        let mut run = spawn_wss(_front.addr, limits());
        let mut conn = raw.accept().await;
        let Some(Message::Text(req)) = conn.next().await else {
            panic!("want the live REQ");
        };
        assert!(req.starts_with(r#"["REQ","live","#), "{req}");
        let event = fixtures::synthetic(1).remove(0);
        conn.send(&frame(true, 1, &event_message(event, HUGE)))
            .await;
        conn.send(&frame(true, 1, br#"["NOTICE","rate limit: slow down"]"#))
            .await;
        conn.send(&frame(true, 1, br#"["EOSE","live"]"#)).await;
        let mut reports = Vec::new();
        loop {
            let r = run.held().await;
            let live = matches!(&r, Report::SessionOpen(o) if o.method == Method::Live);
            reports.push(r);
            if live {
                break;
            }
        }
        assert!(
            matches!(&reports[0], Report::SessionOpen(o) if o.method == Method::Req),
            "the early req session: {reports:?}"
        );
        assert!(
            !reports.iter().any(|r| matches!(r, Report::Refused { .. })),
            "{reports:?}"
        );
        assert_eq!(run.table.paused(&run.url), None);
        one_connection(&run);
    }

    /// A history request answered with a message above the limit: its header and 1,000 B of its payload in one
    /// write. The request ends with the gap at the `Head` mark, and its session counts the bytes read of the
    /// message: its first 128 B and the bytes after them that came in the same read, which no mark counts. The bytes
    /// served today of the status snapshot count them too (`relay_status.served_today`, docs/spec/data.md#postgresql:
    /// "bytes served today (history and audit)"): it is the only message of the history socket.
    #[tokio::test(start_paused = true)]
    async fn history_counts_the_bytes_after_the_head() {
        let Wss {
            raw,
            mut run,
            conn: _live,
            open: _,
            _front,
        } = start().await;
        let w = Window {
            t_from: fixtures::SYNTHETIC_BASE,
            t_to: fixtures::SYNTHETIC_BASE + 1,
        };
        run.actor.history(w, Class::Paged, SessionId(101), None);
        let mut conn = raw.accept().await;
        let Some(Message::Text(req)) = conn.next().await else {
            panic!("want the history REQ");
        };
        let sub = req.split('"').nth(3).expect("a subscription id");
        let mut huge = format!(r#"["EVENT","{sub}",{{"content":""#).into_bytes();
        huge.resize(HUGE, b'x');
        let mut sent = header(true, 1, len(HUGE));
        sent.extend_from_slice(&huge[..1_000]);
        conn.send(&sent).await;

        let open = run.open().await;
        assert_eq!(open.session, SessionId(101));
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        assert_eq!(end.messages, 1);
        assert!((HEAD + 1..=1_000).contains(&end.bytes), "{}", end.bytes);
        assert_eq!(run.actor.status().served_today, end.bytes);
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
            let lines = Lines::start();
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
                assert_eq!((end.messages, end.bytes), (1 + 1, EOSE + HEAD));
                let end =
                    ended_by_keepalive(&mut run, &next, r#"{"limit":0,"start":"resume"}"#).await;
                assert_eq!((end.messages, end.bytes), (0, len(sent) - HEAD));
                (next, end)
            } else {
                let end =
                    ended_by_keepalive(&mut run, &open, r#"{"limit":0,"start":"eose"}"#).await;
                assert_eq!((end.messages, end.bytes), (1, EOSE + len(sent)));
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
            let clock = hold_clock();
            let (cut, read) = if sent >= 128 {
                (
                    resumed(&mut run, &open, "eose").await.1,
                    (0, len(sent) - HEAD),
                )
            } else {
                (open, (1, EOSE + len(sent)))
            };
            let (before, end) = run.until_end().await;
            assert!(before.is_empty(), "{before:?}");
            assert_eq!(
                (end.session, end.status),
                (cut.session, Status::Interrupted)
            );
            assert!(!end.filter.contains("gap"), "{sent} B sent: {}", end.filter);
            assert_eq!((end.messages, end.bytes), read);
            // The next dial waits on the failure ladder.
            drop(clock);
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
        assert_eq!(end.messages, 1 + 1);
        assert!((HEAD..=len(notice.len())).contains(&(end.bytes - EOSE)));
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
        } = start_on(true, limits()).await;
        let events = fixtures::synthetic(2);
        conn.send(&frame(true, 1, &event_message(events[0].clone(), HUGE)))
            .await;
        conn.send(&frame(true, 1, &live_event(&events[1]))).await;
        let (_, next) = resumed(&mut run, &open, "eose").await;
        assert_eq!(
            copy_of(&run.held().await),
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
        } = start_on(true, limits()).await;
        let mut payload = b"\r\n\r\n".to_vec();
        payload.extend(header(true, 1, len(max() + 1)));
        payload.resize(125, b'x');
        conn.send(&frame(true, 9, &payload)).await;
        let event = fixtures::synthetic(1).remove(0);
        conn.send(&frame(true, 1, &live_event(&event))).await;
        assert_eq!(
            copy_of(&run.held().await),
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
            copy_of(&run.held().await),
            (event.id, Method::Live, open.session.0)
        );
        let last = stopped(run).await;
        assert_eq!(last.session, open.session);
        assert!(!last.filter.contains("gap"));
    }

    /// The socket reserve of a live message (docs/spec/flow.md#permits, item 5).
    const RESERVE: usize = 128 * 1024;
    /// The message pool of the actor in `message_pool_before_read`.
    const MESSAGE_POOL: u64 = 1_000;

    /// An actor on a `ws` relay whose bytes the test writes, with a message pool of `MESSAGE_POOL` bytes and its live
    /// session open.
    async fn small_pool() -> (Raw, Run, Conn, Pool, SessionOpen) {
        let raw = Raw::bind().await;
        let pool = Pool::new(POOL_BYTES, POOL_BYTES, MESSAGE_POOL);
        let mut run = spawn_with(raw.addr, pool.clone(), Arc::new(Counter::default()));
        let mut conn = raw.accept().await;
        conn.subscribe().await;
        let open = run.open().await;
        (raw, run, conn, pool, open)
    }

    /// The session end that a message on its way gives, with the clock held.
    async fn ended_held(run: &mut Run) -> SessionEnd {
        let _clock = hold_clock();
        run.end().await
    }

    /// The actor reads what the relay sent, with the clock held: the instant at which it stopped.
    async fn settle(run: &Run) -> i64 {
        let at = run.clock.unix_ms();
        for _ in 0..1_000 {
            turn().await;
        }
        assert_eq!(run.clock.unix_ms(), at, "the clock moved");
        at
    }

    /// The message pool before a large live message: with the whole pool held by the test, a message at the reserve
    /// is read and the event after it comes; one byte over, the socket waits at the header, so the event after it
    /// does not come, the pool stays as the test holds it, and after 10 s unread the live session ends at the instant
    /// the reads stopped. When the test frees the pool the message takes its one byte, both are read, and the pool
    /// returns to 0. A message whose rest is above the whole pool ends the socket with the message-limit gap, as a
    /// message above the limit, also a rest above what the pool holds beside the earlier fragments of the message. A
    /// stop during the wait ends the session at the instant the reads stopped.
    #[tokio::test(start_paused = true)]
    async fn message_pool_before_read() {
        let (_raw, mut run, mut conn, pool, open) = small_pool().await;
        let events = fixtures::synthetic(3);
        let held = pool.try_take(PoolKind::Message, MESSAGE_POOL).unwrap();
        conn.send(&frame(true, 1, &event_message(events[0].clone(), RESERVE)))
            .await;
        conn.send(&frame(true, 1, &live_event(&events[1]))).await;
        assert_eq!(
            copy_of(&run.held().await),
            (events[1].id, Method::Live, open.session.0)
        );

        conn.send(&frame(
            true,
            1,
            &event_message(events[0].clone(), RESERVE + 1),
        ))
        .await;
        conn.send(&frame(true, 1, &live_event(&events[2]))).await;
        let stalled_ms = settle(&run).await;
        assert_eq!(pool.in_use(PoolKind::Message), MESSAGE_POOL);
        let end = run.end().await;
        assert_eq!(
            (end.session, end.status, end.ended_ms),
            (open.session, Status::Interrupted, stalled_ms)
        );
        // The `EOSE` and the two messages before the wait; the waiting one is not read.
        assert_eq!(end.messages, 3);
        let freed_ms = run.clock.unix_ms();
        assert!(freed_ms - stalled_ms > 10_000);
        drop(held);
        let (id, method, _) = copy_of(&run.held().await);
        assert_eq!((id, method), (events[2].id, Method::Live));
        assert_eq!(pool.in_use(PoolKind::Message), 0);
        let unread = run.metrics.read_pause_seconds.get();
        let waited = f64::from(u32::try_from(freed_ms - stalled_ms).unwrap()) / 1_000.0;
        assert!(
            (unread - waited).abs() < 1e-9,
            "{unread} s, waited {waited} s"
        );
        run.stop(Stop::Clean).await;

        // The rest is above the whole pool: it can never be held.
        let (raw, mut run, mut conn, pool, open) = small_pool().await;
        let rest = usize::try_from(MESSAGE_POOL).unwrap() + 1;
        conn.send(&frame(
            true,
            1,
            &event_message(events[0].clone(), RESERVE + rest),
        ))
        .await;
        let end = ended_held(&mut run).await;
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        assert_eq!(pool.in_use(PoolKind::Message), 0);
        let _again = raw.accept().await;
        drop(run);

        // A message in two fragments: the first holds 600 B of the pool, and the rest of the second, 900 B, is above
        // what the pool holds beside them. It would wait on itself: it ends the socket as one above the whole pool.
        let (raw, mut run, mut conn, pool, open) = small_pool().await;
        let message = event_message(events[0].clone(), RESERVE + 1_500);
        conn.send(&frame(false, 1, &message[..RESERVE + 600])).await;
        conn.send(&frame(true, 0, &message[RESERVE + 600..])).await;
        let end = ended_held(&mut run).await;
        assert_eq!(
            (end.session, end.status),
            (open.session, Status::Interrupted)
        );
        assert!(
            end.filter.ends_with(r#","gap":"message_limit"}"#),
            "{}",
            end.filter
        );
        assert_eq!(pool.in_use(PoolKind::Message), 0);
        let _again = raw.accept().await;
        drop(run);

        // A stop while the message waits: the session ends at the instant the reads stopped, not at the stop, and
        // counts the `EOSE` only.
        let (_raw, run, mut conn, pool, open) = small_pool().await;
        let held = pool.try_take(PoolKind::Message, 1).unwrap();
        conn.send(&frame(
            true,
            1,
            &event_message(events[0].clone(), RESERVE + 1_000),
        ))
        .await;
        let stalled_ms = settle(&run).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let last = stopped(run).await;
        assert_eq!(
            (last.session, last.ended_ms, last.messages),
            (open.session, stalled_ms, 1)
        );
        drop(held);
        assert_eq!(pool.in_use(PoolKind::Message), 0);
    }
}
