//! Property: a live session that ends `interrupted` writes one log line at `debug` with its relay and the
//! cause, which its end carries too; a live session that ends with another status writes none and has no cause. The relay is its id, never its URL
//! (docs/spec/code.md#logs).
//! The test reads the lines of its own actor, also when the actor of another thread wrote the line first.
//! Source of truth: the way each case ends the session, made here with the replay server: it kills the relay, sends
//! a `CLOSED`, answers no ping, pushes a message above the message limit, or the test stops the actor.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

mod live {
    use bigbrotr_core::session::Status;
    use bigbrotr_net::actor::{Report, SessionEnd, Stop};
    use bigbrotr_replay::{Hostile, fixtures};
    use tracing::Level;

    use crate::common::actor::{config, replay, spawn};
    use crate::common::log::{Line, Lines};

    /// How the test ends the live session.
    #[derive(Clone, Copy, Debug)]
    enum Ending {
        Kill,
        Closed(&'static str),
        NoPong,
        /// A live message above the message limit: the socket stays, and the live session ends at it.
        Huge,
        Stop(Stop),
        /// The handle drops with no stop, as when collect ends with no clean stop.
        Dropped,
    }

    /// The live session of a replay relay, ended by `ending`; its end row and the actor's lines of an
    /// interrupted session, up to that row.
    async fn end(ending: Ending, lines: &Lines) -> (SessionEnd, Vec<Line>) {
        let hostile = match ending {
            Ending::NoPong => vec![Hostile::NoPong],
            _ => Vec::new(),
        };
        let normal = usize::from(hostile.is_empty());
        let net = replay(config(Vec::new(), normal, hostile)).await;
        let mut run = spawn(Some((&net, 0)), None);
        let url = run.url.to_string();
        let open = run.open().await;
        lines.take();
        let end = match ending {
            Ending::Kill => {
                net.kill(0).await;
                run.end().await
            }
            Ending::Closed(text) => {
                net.closed(0, text);
                run.end().await
            }
            Ending::NoPong => run.end().await,
            Ending::Huge => {
                let mut huge = fixtures::synthetic(1).remove(0);
                huge.content = "x".repeat(612_000);
                net.publish(0, huge);
                run.end().await
            }
            Ending::Stop(why) => {
                let rest = run.stop(why).await;
                let [Report::SessionEnd(end)] = rest.as_slice() else {
                    panic!("{ending:?}: want one session end: {rest:?}");
                };
                end.clone()
            }
            Ending::Dropped => {
                drop(run.actor);
                match run.reports.recv().await {
                    Some(Report::SessionEnd(end)) => end,
                    other => panic!("{ending:?}: want a session end: {other:?}"),
                }
            }
        };
        assert_eq!(end.session, open.session, "{ending:?}");
        let got = lines.take();
        for l in &got {
            assert!(
                !l.fields.values().any(|v| v.contains(&url)),
                "{ending:?}: a line holds the URL: {l:?}"
            );
        }
        (end, got)
    }

    /// An actor on a thread of its own, which reads no lines, ends its live session `interrupted`: that thread is the
    /// first of the process at that line of the actor, as a parallel test can be. With a subscriber per thread,
    /// tracing then kept the line off for every thread (`common::log`).
    fn another_thread_logs_first() {
        let other = async {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            let open = run.open().await;
            net.kill(0).await;
            assert_eq!(run.end().await.session, open.session);
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        std::thread::spawn(move || runtime.block_on(other))
            .join()
            .unwrap();
    }

    /// Each socket end that interrupts the live session gives one line with the relay id, the session and the cause;
    /// a `CLOSED` with a refusal prefix and a clean stop give none. A handle that drops with no stop gives none either:
    /// collect ends then with no clean stop (the exit 1 of a lost schema lock) and writes no row of the end, so a line
    /// would make the session look closed (the finding of #658).
    #[tokio::test(start_paused = true)]
    async fn interrupted_live_session_logs_cause() {
        let lines = Lines::start();
        another_thread_logs_first();
        for (ending, cause) in [
            (Ending::Kill, Some("read_error")),
            (Ending::Closed("error: shutting down"), Some("closed:error")),
            (Ending::Closed("bye"), Some("closed:other")),
            (Ending::NoPong, Some("missed_pongs")),
            (Ending::Huge, Some("message_limit")),
            (Ending::Stop(Stop::Removed), Some("stop")),
            (Ending::Closed("auth-required: sign in"), None),
            (Ending::Closed("rate-limited: slow down"), None),
            (Ending::Stop(Stop::Clean), None),
        ] {
            let (end, got) = end(ending, &lines).await;
            let Some(cause) = cause else {
                assert_ne!(end.status, Status::Interrupted, "{ending:?}");
                assert!(got.is_empty(), "{ending:?}: {got:?}");
                assert_eq!(end.cause, None, "{ending:?}");
                continue;
            };
            assert_eq!(end.status, Status::Interrupted, "{ending:?}");
            let want = Line {
                level: Level::DEBUG,
                message: "live session interrupted".to_owned(),
                fields: [
                    ("relay_id", "7".to_owned()),
                    ("session", end.session.0.to_string()),
                    ("cause", cause.to_owned()),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
            };
            assert_eq!(got, [want], "{ending:?}");
            assert_eq!(end.cause.as_deref(), Some(cause), "{ending:?}");
        }
        let (end, got) = end(Ending::Dropped, &lines).await;
        assert_eq!(end.status, Status::Interrupted);
        assert!(got.is_empty(), "{got:?}");
    }
}
