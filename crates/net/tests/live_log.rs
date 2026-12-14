//! Property: a live session that ends `interrupted` writes one log line at `warn` with its relay and the cause; a
//! live session that ends with another status writes none. The relay is its id, never its URL
//! (docs/spec/code.md#logs).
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
    }

    /// The live session of a replay relay, ended by `ending`; its end row and the actor's lines at `warn` and
    /// above, up to that row.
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

    /// Each socket end that interrupts the live session gives one line with the relay id, the session and the cause;
    /// a `CLOSED` with a refusal prefix and a clean stop give none.
    #[tokio::test(start_paused = true)]
    async fn interrupted_live_session_logs_cause() {
        let lines = Lines::default();
        let _guard = lines.install();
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
                continue;
            };
            assert_eq!(end.status, Status::Interrupted, "{ending:?}");
            let want = Line {
                level: Level::WARN,
                message: "live session interrupted".to_owned(),
                fields: [
                    ("relay", "7".to_owned()),
                    ("session", end.session.0.to_string()),
                    ("cause", cause.to_owned()),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
            };
            assert_eq!(got, [want], "{ending:?}");
        }
    }
}
