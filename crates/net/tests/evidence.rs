//! Property: with `Shared::evidence` the actor gives collect its evidence for the census (docs/spec/collect.md#backoff,
//! "collect's evidence for the census"; docs/spec/census.md#check-result): one report for each dial of its live and
//! history sockets (the address and family, or the reason with the kept headers, and the open sockets of the host
//! when the dial started); one report of the first answer of each live `REQ` (`EOSE`, an event, `CLOSED`, `AUTH`,
//! or 30 s of silence), with its delay; and the `EVENT`, `EOSE`, `OK` and `NEG-MSG` messages and the pongs that its
//! sockets received, per 5-min bucket at their receive time, never a `NOTICE`, a `CLOSED` or an `AUTH`. The new
//! connections of a table keep the gap of its global pace.
//! Source of truth: the replay relays (their addresses, their accept log, the pings they answered), the frames of the
//! tap and the waits that it plays on the tokio clock; never the code of the actor.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Class, EventId, Method, RelayId, SessionId, Window};
use bigbrotr_net::actor::{Delivered, Dial, FirstAnswer, LocalSet, Report, Stop};
use bigbrotr_net::addr::{CONNECTIONS_PER_RELAY, Clock, Kind, Table};
use bigbrotr_net::dial::{DialError, Dns, Family, Kept};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, sized_at, synthetic};
use bigbrotr_replay::{Class as ReplayClass, Header, Hostile, Nip77, Refusal};
use common::DAY;
use common::actor::{
    BASE_MS, POOL_BYTES, Run, config, limits, most_within, replay, spawn_evidence,
    spawn_history_evidence, turn,
};
use common::tap::{Play, Tap, Up};
use tokio::time::Instant;

/// The span of a bucket of `Report::Delivered`: 5 min of UTC (docs/spec/collect.md#backoff).
const BUCKET_MS: i64 = 300_000;

/// The next report that is not a session row, a copy or a NIP-77 list.
async fn next_evidence(run: &mut Run) -> Report {
    loop {
        match run.next().await {
            Report::SessionOpen(_)
            | Report::SessionEnd(_)
            | Report::Copy { .. }
            | Report::Need { .. }
            | Report::Have { .. }
            | Report::Piece { .. } => {}
            other => return other,
        }
    }
}

/// The next `Report::Dial`.
async fn next_dial(run: &mut Run) -> Dial {
    loop {
        if let Report::Dial(d) = run.next().await {
            return *d;
        }
    }
}

/// A live `REQ` of the actor, as the tap sees it.
fn live_req(text: &str) -> bool {
    text.starts_with(r#"["REQ","live""#)
}

/// The tap answers the live `REQ` in place of the relay with `answers`, each after its wait in seconds from the
/// moment the tap got the request; every other frame passes.
fn answer_live(answers: Vec<(u64, String)>) -> Play {
    let answers: Vec<(Duration, String)> = answers
        .into_iter()
        .map(|(s, text)| (Duration::from_secs(s), text))
        .collect();
    Play {
        up: Box::new(move |text| {
            if live_req(text) {
                Up::Later(answers.clone())
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    }
}

/// The live dial of an actor gives the address and family it reached and its phases, with no other socket of the
/// host open; its history dial counts the open live socket; an actor of another relay of the same host counts both;
/// the sockets of a stopped actor leave the count. Source of truth: the replay relay's address and its accept log.
#[tokio::test(start_paused = true)]
async fn each_dial_reports_its_socket() {
    let corpus = synthetic(3);
    let net = replay(config(corpus.clone(), 3, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    let live = next_dial(&mut run).await;
    let accepted = net.counters(0).upgrades;
    assert_eq!(accepted.len(), 1);
    assert_eq!(live.relay, RelayId(7));
    assert_eq!(live.kind, Kind::Live);
    assert_eq!(live.host_sockets, 0);
    assert!(BASE_MS <= live.at_ms && live.at_ms <= run.clock.unix_ms_at(accepted[0]));
    let opened = live.outcome.unwrap();
    assert_eq!(opened.peer, net.addr(0));
    assert_eq!(opened.family, Family::V4);
    // A host name: looked up; `ws`: no TLS.
    assert!(opened.phases.dns_ms.is_some() && opened.phases.tls_ms.is_none());
    assert!(opened.phases.upgrade_ms.is_some() && opened.phases.ms.is_some());

    run.actor
        .fetch(corpus.iter().map(|e| e.id).collect(), SessionId(100));
    let history = next_dial(&mut run).await;
    assert_eq!(history.kind, Kind::Other);
    // The live socket of the relay was open: one upgrade, no socket closed.
    assert_eq!(history.host_sockets, 1);
    assert_eq!(history.outcome.unwrap().peer, net.addr(0));
    loop {
        if let Report::Fetched { .. } = run.next().await {
            break;
        }
    }

    let mut other = run.beside(net.addr(1), RelayId(8));
    let beside = next_dial(&mut other).await;
    assert_eq!(net.counters(0).upgrades.len(), 2);
    assert_eq!(beside.host_sockets, 2);

    // A stop in the middle: the sockets that drop leave the count that the next dial reads.
    let (table, url) = (run.table.clone(), run.url.clone());
    run.stop(Stop::Removed).await;
    assert_eq!(table.host_sockets(&url), 1);
    other.stop(Stop::Removed).await;
    assert_eq!(table.host_sockets(&url), 0);
}

/// A dial that failed gives its reason: a name with no address fails at the lookup, with no address; an upgrade that a
/// relay refuses with 429 keeps `Retry-After` and the other kept headers and the address that TCP reached, and the
/// refusal follows. Source of truth: the resolver of the test, the address of the replay relay, and the headers that
/// it was told to send.
#[tokio::test(start_paused = true)]
async fn a_failed_dial_reports_its_reason() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    *run.address.lock().unwrap() = None;
    let failed = next_dial(&mut run).await.outcome.unwrap_err();
    assert_eq!(failed.reason, DialError::Dns(Dns::NoName));
    assert_eq!(failed.kept, Kept::default());
    assert_eq!(failed.peer, None);
    assert!(failed.phases.dns_ms.is_some() && failed.phases.tcp_ms.is_none());
    assert_eq!(net.counters(0).upgrades.len(), 0);

    let refuse = Hostile::Refuse(Refusal::Upgrade {
        status: 429,
        retry_after_s: Some(120),
        headers: vec![
            (Header::Server, "nginx".to_owned()),
            (Header::Via, "1.1 cache".to_owned()),
        ],
    });
    let hostile = replay(config(Vec::new(), 0, vec![refuse])).await;
    let mut run = spawn_evidence(hostile.addr(0));
    let refused = next_dial(&mut run).await.outcome.unwrap_err();
    assert_eq!(refused.reason, DialError::Http(429));
    assert_eq!(refused.peer, Some(hostile.addr(0)));
    assert_eq!(
        refused.kept,
        Kept {
            retry_after: Some("120".to_owned()),
            server: Some("nginx".to_owned()),
            cf_mitigated: None,
            via: Some("1.1 cache".to_owned()),
        }
    );
    assert!(refused.phases.upgrade_ms.is_some());
    assert!(matches!(run.next().await, Report::Refused { .. }));
}

/// The `at` of a dial is the instant at which the table counted it, not the start of its wait in the table: a live
/// dial that waits for the pause of its host is at the end of the pause, and one that waits for the new connections
/// of the hour of its relay is in the next UTC hour, the hour that the table counted it in (docs/spec/census.md#pace,
/// step 6: "the instant of its count in the shared budget"); so is a dial that the relay then refuses with 429 on the
/// upgrade. A dial that fails at the lookup was never counted, so it is at its start. Source of truth: the pause that
/// the test set, the UTC hour of `BASE_MS` by hand (860 s into it), the upgrade time that the replay relay counts, and
/// the paused clock at the spawn of the actor.
#[tokio::test(start_paused = true)]
async fn a_dial_is_at_its_count() {
    let next_hour_ms = BASE_MS - 860_000 + 3_600_000;

    // A name with no address: no count, no wait; the start of the dial.
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    *run.address.lock().unwrap() = None;
    let unresolved = next_dial(&mut run).await;
    assert_eq!(
        unresolved.outcome.unwrap_err().reason,
        DialError::Dns(Dns::NoName)
    );
    assert_eq!(unresolved.at_ms, BASE_MS);

    // The hour of the relay is spent, then the relay refuses the upgrade: the row is in the hour of its count.
    let refuse = Hostile::Refuse(Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    });
    let hostile = replay(config(Vec::new(), 0, vec![refuse])).await;
    let mut run = spawn_evidence(hostile.addr(0));
    for _ in 0..CONNECTIONS_PER_RELAY {
        drop(
            run.table
                .try_admit(&run.url, &[hostile.addr(0)], Kind::Other)
                .unwrap(),
        );
    }
    let refused = next_dial(&mut run).await;
    let reported_ms = run.clock.unix_ms();
    assert_eq!(refused.outcome.unwrap_err().reason, DialError::Http(429));
    assert!(
        next_hour_ms <= refused.at_ms && refused.at_ms <= reported_ms,
        "{} not in [{next_hour_ms}, {reported_ms}]",
        refused.at_ms
    );

    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    let until_ms = BASE_MS + 600_000;
    run.table.pause(
        &run.url,
        Pause {
            until_ms,
            wait_s: 600,
        },
    );
    let paused = next_dial(&mut run).await;
    assert_eq!(paused.kind, Kind::Live);
    let upgraded = run.clock.unix_ms_at(net.counters(0).upgrades[0]);
    assert!(
        until_ms <= paused.at_ms && paused.at_ms <= upgraded,
        "{} not in [{until_ms}, {upgraded}]",
        paused.at_ms
    );

    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    for _ in 0..CONNECTIONS_PER_RELAY {
        drop(
            run.table
                .try_admit(&run.url, &[net.addr(0)], Kind::Other)
                .unwrap(),
        );
    }
    let spent = next_dial(&mut run).await;
    let upgraded = run.clock.unix_ms_at(net.counters(0).upgrades[0]);
    assert!(
        next_hour_ms <= spent.at_ms && spent.at_ms <= upgraded,
        "{} not in [{next_hour_ms}, {upgraded}]",
        spent.at_ms
    );
}

/// Race: a dial that waits for the pause of its host when `stop` comes tried no connection and gives no report.
#[tokio::test(start_paused = true)]
async fn a_dial_stopped_while_it_waits_gives_none() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    let until_ms = run.clock.unix_ms() + 3_600_000;
    run.table.pause(
        &run.url,
        Pause {
            until_ms,
            wait_s: 3_600,
        },
    );
    // The actor waits in the table: its lookup is the fact that it started.
    run.lookups.recv().await.unwrap();
    let rest = run.stop(Stop::Removed).await;
    assert!(
        !rest.iter().any(|r| matches!(r, Report::Dial(_))),
        "{rest:?}"
    );
    assert_eq!(net.counters(0).upgrades.len(), 0);
}

/// The first answer of the live `REQ`, its delay the wait that the tap played: `EOSE`; an event; `CLOSED` with its
/// text; an `AUTH` challenge; 30 s of silence. A `NOTICE` and a `CLOSED` of another subscription are no answer, and
/// an answer after the first gives no second report.
#[tokio::test(start_paused = true)]
async fn first_answer_of_the_live_req() {
    let corpus = synthetic(1);
    let event = String::from_utf8(corpus[0].to_json()).unwrap();
    let eose = r#"["EOSE","live"]"#.to_owned();
    // The case, the frames that the tap answers with (each after its wait in seconds), the first answer, its delay.
    type Case = (&'static str, Vec<(u64, String)>, FirstAnswer, i64);
    let cases: Vec<Case> = vec![
        ("eose", vec![(7, eose.clone())], FirstAnswer::Eose, 7_000),
        (
            "event",
            vec![
                (3, format!(r#"["EVENT","live",{event}]"#)),
                (5, eose.clone()),
            ],
            FirstAnswer::Event,
            3_000,
        ),
        (
            "closed",
            vec![(
                2,
                r#"["CLOSED","live","auth-required: members only"]"#.to_owned(),
            )],
            FirstAnswer::Closed("auth-required: members only".to_owned()),
            2_000,
        ),
        (
            "auth",
            vec![
                (4, r#"["AUTH","challenge-1"]"#.to_owned()),
                (6, eose.clone()),
            ],
            FirstAnswer::Auth,
            4_000,
        ),
        (
            "not answers",
            vec![
                (1, r#"["NOTICE","hello"]"#.to_owned()),
                (2, r#"["CLOSED","other","error: no"]"#.to_owned()),
                (8, eose.clone()),
            ],
            FirstAnswer::Eose,
            8_000,
        ),
        ("silence", Vec::new(), FirstAnswer::Silence, 30_000),
    ];
    for (case, answers, want, ms) in cases {
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), answer_live(answers)).await;
        let mut run = spawn_evidence(tap.addr);
        assert!(
            matches!(next_evidence(&mut run).await, Report::Dial(_)),
            "{case}"
        );
        match next_evidence(&mut run).await {
            Report::Answered {
                relay,
                asked_ms,
                ms: got,
                answer,
            } => {
                assert_eq!(
                    (relay, answer, got),
                    (RelayId(7), want.clone(), Some(ms)),
                    "{case}"
                );
                assert!(asked_ms >= BASE_MS, "{case}");
            }
            other => panic!("{case}: want the first answer, got {other:?}"),
        }
        // The `EOSE` after the challenge: the live session starts, and no second report came. (After an event the
        // relay ignored `limit:0`: the `REQ` that replaces the subscription gets its own report.)
        if want == FirstAnswer::Auth {
            let open = loop {
                match run.next().await {
                    Report::SessionOpen(o) if o.method == Method::Live => break o,
                    Report::Answered { .. } => panic!("{case}: a second first answer"),
                    _ => {}
                }
            };
            assert_eq!(open.method, Method::Live);
        }
        let rest = run.stop(Stop::Removed).await;
        assert!(
            !rest.iter().any(|r| matches!(r, Report::Answered { .. })),
            "{case}: {rest:?}"
        );
    }
}

/// Race: the socket closes before its live `REQ` got any answer: that `REQ` gives no report, and the `REQ` of the
/// next socket gives its own. Source of truth: the tap closes the first connection at its live `REQ`.
#[tokio::test(start_paused = true)]
async fn a_lost_socket_gives_no_first_answer() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let first = AtomicBool::new(true);
    let play = Play {
        up: Box::new(move |text| {
            if live_req(text) && first.swap(false, Ordering::SeqCst) {
                Up::Close
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_evidence(tap.addr);
    let one = next_dial(&mut run).await;
    let two = loop {
        match next_evidence(&mut run).await {
            Report::Dial(d) => break *d,
            Report::Answered { .. } => panic!("an answer of the lost socket"),
            _ => {}
        }
    };
    assert!(two.at_ms > one.at_ms);
    match next_evidence(&mut run).await {
        Report::Answered {
            asked_ms, answer, ..
        } => {
            assert_eq!(answer, FirstAnswer::Eose);
            assert!(asked_ms >= two.at_ms);
        }
        other => panic!("want the first answer of the second socket, got {other:?}"),
    }
    // Only the second connection got its live `REQ` to the relay.
    assert_eq!(net.counters(0).reqs.len(), 1);
}

/// Restricted (review of #1850, must-fix 2): the `EOSE` that answers the live `REQ` after 1 s waits for its live
/// permit, because the test holds the whole live pool. A wait of ours is no delay of the relay: the first answer is
/// the `EOSE` after 1,000 ms, not 30 s of silence. Source of truth: the wait that the tap plays, and the pool that
/// the test holds.
#[tokio::test(start_paused = true)]
async fn a_first_answer_that_waits_for_its_permit_is_no_silence() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let tap = Tap::play(
        net.addr(0),
        answer_live(vec![(1, r#"["EOSE","live"]"#.to_owned())]),
    )
    .await;
    let mut run = spawn_evidence(tap.addr);
    let size = run.pool.size(PoolKind::Live);
    let held = run.pool.try_take(PoolKind::Live, size).unwrap();
    loop {
        if let Report::Answered { answer, ms, .. } = next_evidence(&mut run).await {
            assert_eq!((answer, ms), (FirstAnswer::Eose, Some(1_000)));
            break;
        }
    }
    drop(held);
    run.stop(Stop::Removed).await;
}

/// Restricted (review of #1850, must-fix 2, and round 2, must-fix 1): collect holds the reads of the relay
/// (`Handle::hold_reads`) for 60 s, and the answer that the relay sends in that time waits unread. That is no silence
/// of the relay: when the hold ends the first answer is the one that the relay sent. Its time is not known, so it has
/// no delay (docs/spec/census.md#check-result): never 0 ms, also not for a `CLOSED` failure. The cases: the `REQ` goes
/// out while the reads are held, the relay answers 1 s later with `EOSE`, or with `CLOSED` and an error; the `REQ`
/// goes out before the hold, the hold starts 2 s later, and the relay answers 5 s after the `REQ`. Source of truth:
/// the waits that the tap plays and the test's own paused clock, which only `advance` moves past the hold.
#[tokio::test(start_paused = true)]
async fn a_first_answer_held_unread_has_no_delay() {
    // The case, whether the hold starts before the `REQ`, the answer of the relay (after its wait in seconds), the
    // first answer.
    type Case = (&'static str, bool, (u64, String), FirstAnswer);
    let cases: Vec<Case> = vec![
        (
            "eose in the hold",
            true,
            (1, r#"["EOSE","live"]"#.to_owned()),
            FirstAnswer::Eose,
        ),
        (
            "closed in the hold",
            true,
            (1, r#"["CLOSED","live","error: boom"]"#.to_owned()),
            FirstAnswer::Closed("error: boom".to_owned()),
        ),
        (
            "hold after the req",
            false,
            (5, r#"["EOSE","live"]"#.to_owned()),
            FirstAnswer::Eose,
        ),
    ];
    for (case, held_at_req, answer, want) in cases {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), answer_live(vec![answer])).await;
        let mut run = spawn_evidence(tap.addr);
        run.actor.hold_reads(held_at_req);
        assert!(
            matches!(next_evidence(&mut run).await, Report::Dial(_)),
            "{case}"
        );
        for _ in 0..TURNS {
            if tap.log().iter().any(|f| f.out && live_req(&f.text)) {
                break;
            }
            turn().await;
        }
        assert!(
            tap.log().iter().any(|f| f.out && live_req(&f.text)),
            "{case}"
        );
        if !held_at_req {
            tokio::time::advance(Duration::from_secs(2)).await;
            run.actor.hold_reads(true);
            for _ in 0..TURNS {
                turn().await;
            }
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        run.actor.hold_reads(false);
        match next_evidence(&mut run).await {
            Report::Answered { answer, ms, .. } => assert_eq!((answer, ms), (want, None), "{case}"),
            other => panic!("{case}: want the first answer, got {other:?}"),
        }
        run.stop(Stop::Removed).await;
    }
}

/// Hostile (review of #1850, round 3): the system clock steps between the live `REQ` and its first answer, as at an
/// NTP step or a VM resume. The delay of the answer is the wait that the tap played, on the monotonic clock: never
/// negative (a step back of 5 s), never 0 ms for a `CLOSED` failure (a step back of 3 s), never an hour (a step
/// forward of 1 h); so for an event above the message limit, whose answer is its mark, and for the 30 s of silence.
/// `asked_ms` stays the Unix time of the `REQ` before the step. Source of truth: the waits that the tap plays on the
/// tokio clock; the test steps only the Unix time of the actor's clock (`Paused::step`), 1 s after the `REQ`.
#[tokio::test(start_paused = true)]
async fn a_clock_step_moves_no_first_answer_delay() {
    const BACK_5_S: i64 = -5_000;
    const BACK_3_S: i64 = -3_000;
    const FORWARD_1_H: i64 = 3_600_000;
    let eose = (3, r#"["EOSE","live"]"#.to_owned());
    let closed = (3, r#"["CLOSED","live","error: boom"]"#.to_owned());
    let failed = FirstAnswer::Closed("error: boom".to_owned());
    let huge = format!(
        r#"["EVENT","live",{{"content":"{}"}}]"#,
        "a".repeat(limits().message_max)
    );
    // The case, the step of the Unix time, the answer of the relay (after its wait in seconds), the first answer,
    // its delay.
    type Case = (&'static str, i64, Option<(u64, String)>, FirstAnswer, i64);
    let cases: Vec<Case> = vec![
        (
            "back 5 s, eose",
            BACK_5_S,
            Some(eose.clone()),
            FirstAnswer::Eose,
            3_000,
        ),
        (
            "back 5 s, closed",
            BACK_5_S,
            Some(closed.clone()),
            failed.clone(),
            3_000,
        ),
        ("back 3 s, closed", BACK_3_S, Some(closed), failed, 3_000),
        (
            "forward 1 h, eose",
            FORWARD_1_H,
            Some(eose),
            FirstAnswer::Eose,
            3_000,
        ),
        (
            "back 5 s, an event above the message limit",
            BACK_5_S,
            Some((3, huge)),
            FirstAnswer::Event,
            3_000,
        ),
        (
            "back 5 s, silence",
            BACK_5_S,
            None,
            FirstAnswer::Silence,
            30_000,
        ),
        (
            "forward 1 h, silence",
            FORWARD_1_H,
            None,
            FirstAnswer::Silence,
            30_000,
        ),
    ];
    for (case, step, answer, want, delay) in cases {
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), answer_live(answer.into_iter().collect())).await;
        let mut run = spawn_evidence(tap.addr);
        assert!(
            matches!(next_evidence(&mut run).await, Report::Dial(_)),
            "{case}"
        );
        for _ in 0..TURNS {
            if tap.log().iter().any(|f| f.out && live_req(&f.text)) {
                break;
            }
            turn().await;
        }
        assert!(
            tap.log().iter().any(|f| f.out && live_req(&f.text)),
            "{case}"
        );
        let asked = run.clock.unix_ms();
        tokio::time::advance(Duration::from_secs(1)).await;
        run.clock.step(step);
        match next_evidence(&mut run).await {
            Report::Answered {
                asked_ms,
                ms,
                answer,
                ..
            } => assert_eq!((answer, ms, asked_ms), (want, Some(delay), asked), "{case}"),
            other => panic!("{case}: want the first answer, got {other:?}"),
        }
        run.stop(Stop::Removed).await;
    }
}

/// The history part of an actor whose report channel (64 places) is full: the dial and 63 copies of a body fetch of 64
/// ids, all at 25 s, while collect reads nothing; the bucket of the paused clock ends at 40 s. The relay sends an `OK`
/// at 45 s, the last event at 70 s and the `EOSE` at 71 s. The last value is the text of that `OK`.
async fn full_channel() -> (bigbrotr_replay::Handle, Tap, Run, String) {
    let corpus = synthetic(64);
    let net = replay(config(corpus.clone(), 1, Vec::new())).await;
    let events: Vec<String> = corpus
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();
    let ok = format!(r#"["OK","{}",true,""]"#, "0".repeat(64));
    let ok_down = ok.clone();
    let play = Play {
        up: Box::new(move |text| {
            if !text.starts_with(r#"["REQ""#) {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let event = |e: &String| format!(r#"["EVENT","{sub}",{e}]"#);
            let mut answer: Vec<(Duration, String)> = events[..63]
                .iter()
                .map(|e| (Duration::ZERO, event(e)))
                .collect();
            answer.push((Duration::from_secs(20), ok.clone()));
            answer.push((Duration::from_secs(45), event(&events[63])));
            answer.push((Duration::from_secs(46), format!(r#"["EOSE","{sub}"]"#)));
            Up::Later(answer)
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let run = spawn_history_evidence(tap.addr);
    assert_eq!(FIRST_END_MS.rem_euclid(BUCKET_MS), 0);
    tokio::time::advance(Duration::from_secs(25)).await;
    run.actor
        .fetch(corpus.iter().map(|e| e.id).collect(), SessionId(100));
    for _ in 0..10 * TURNS {
        if run.reports.len() == 64 {
            break;
        }
        turn().await;
    }
    assert_eq!(run.reports.len(), 64);
    (net, tap, run, ok_down)
}

/// Restricted: on the history socket the count of a bucket that ended waits 25 s for room in the report channel
/// (`full_channel`), because collect reads nothing then, and it goes out once, though the `OK` of the next bucket
/// comes while it waits. The part of that wait that stops the reads is our own brake, not silence of the relay
/// (docs/spec/collect.md#req-walk, rule 7): the last event, which the relay sends 25 s after the `OK` before it and
/// 15 s past the 30 s silence limit, is read, and the body fetch misses no id. Source of truth: the waits that the tap
/// plays and the test's own paused clock, which only `advance` moves past the blocked report.
#[tokio::test(start_paused = true)]
async fn a_blocked_count_is_no_silence() {
    let (_net, tap, mut run, ok) = full_channel().await;
    tokio::time::advance(Duration::from_secs(20)).await;
    for _ in 0..TURNS {
        if tap.log().iter().any(|f| !f.out && f.text == ok) {
            break;
        }
        turn().await;
    }
    // The `OK` came: the count of the bucket before it waits for room.
    for _ in 0..TURNS {
        turn().await;
    }
    assert_eq!(run.reports.len(), 64);
    tokio::time::advance(Duration::from_secs(20)).await;
    let (mut copies, mut delivered) = (0, Vec::new());
    let missed = loop {
        match run.next().await {
            Report::Copy { .. } => copies += 1,
            Report::Delivered(d) => delivered.push(d),
            Report::Fetched { missed, .. } => break missed,
            _ => {}
        }
    };
    assert_eq!((missed, copies), (Vec::new(), 64));
    assert_eq!(run.actor.status().silence_closes, 0);
    settle(&mut run, &mut delivered).await;
    assert_eq!(delivered.len(), 2, "one for each bucket: {delivered:?}");
    assert_eq!(summed(&delivered), received(&tap));
}

/// Race: a stop comes while the count of a bucket that ended waits for room in the full report channel
/// (`full_channel`): the count still goes out, once, before the actor ends. Source of truth: the log of the tap.
#[tokio::test(start_paused = true)]
async fn a_stop_at_a_full_channel_loses_no_count() {
    let (_net, tap, mut run, _) = full_channel().await;
    tokio::time::advance(Duration::from_secs(15)).await;
    for _ in 0..TURNS {
        turn().await;
    }
    assert_eq!(run.clock.unix_ms(), FIRST_END_MS);
    run.actor.stop(Stop::Removed);
    for _ in 0..TURNS {
        turn().await;
    }
    let mut delivered = Vec::new();
    while let Some(r) = run.reports.recv().await {
        if let Report::Delivered(d) = r {
            delivered.push(d);
        }
    }
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert_eq!(summed(&delivered), received(&tap));
    assert_eq!(summed(&delivered), (63, 63));
}

/// Every `EVENT`, `EOSE`, `OK` and `NEG-MSG` that the live and the history socket received counts, at its receive
/// time; a `NOTICE`, an `AUTH` and a `CLOSED` do not. The tap answers the live `REQ` with one of each at known waits,
/// and a NIP-77 session and a body fetch run on the history socket, all before the first ping. Source of truth: the
/// tap's log of the frames it sent the actor, and the waits it played.
#[tokio::test(start_paused = true)]
async fn deliveries_count_what_the_sockets_received() {
    let corpus = synthetic(12);
    let mut cfg = config(corpus.clone(), 1, Vec::new());
    cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = replay(cfg).await;
    let ok = format!(r#"["OK","{}",true,""]"#, "0".repeat(64));
    let play = answer_live(vec![
        (1, r#"["NOTICE","hello"]"#.to_owned()),
        (2, r#"["AUTH","challenge-1"]"#.to_owned()),
        (3, ok),
        (4, r#"["CLOSED","other","error: no"]"#.to_owned()),
        (5, r#"["EOSE","live"]"#.to_owned()),
    ]);
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_evidence(tap.addr);
    let mut delivered = Vec::new();
    let asked_ms = loop {
        match run.next().await {
            Report::Answered { asked_ms, .. } => break asked_ms,
            Report::Delivered(d) => delivered.push(d),
            _ => {}
        }
    };
    loop {
        match run.next().await {
            Report::SessionOpen(o) if o.method == Method::Live => break,
            Report::Delivered(d) => delivered.push(d),
            _ => {}
        }
    }

    let window = Window {
        t_from: SYNTHETIC_BASE - DAY,
        t_to: SYNTHETIC_BASE + DAY,
    };
    run.actor.history(
        window,
        Class::Nip77,
        SessionId(100),
        Some(LocalSet::default()),
    );
    let mut need: Vec<EventId> = Vec::new();
    loop {
        match run.next().await {
            Report::Need { ids, .. } => need.extend(ids),
            Report::SessionEnd(e) if e.session == SessionId(100) => break,
            Report::Delivered(d) => delivered.push(d),
            _ => {}
        }
    }
    assert_eq!(need.len(), corpus.len());
    run.actor.fetch(need, SessionId(101));
    loop {
        match run.next().await {
            Report::Fetched { .. } => break,
            Report::Delivered(d) => delivered.push(d),
            _ => {}
        }
    }
    // No ping yet: the tap answers pings itself as well as forwarding them, so its log holds every message counted.
    assert!(run.clock.unix_ms() - BASE_MS < 60_000);
    let rest = run.stop(Stop::Removed).await;
    delivered.extend(rest.into_iter().filter_map(|r| match r {
        Report::Delivered(d) => Some(d),
        _ => None,
    }));

    let down: Vec<String> = tap
        .log()
        .into_iter()
        .filter(|f| !f.out)
        .map(|f| f.head().0.to_owned())
        .collect();
    let counted = down
        .iter()
        .filter(|k| matches!(k.as_str(), "EVENT" | "EOSE" | "OK" | "NEG-MSG"))
        .count();
    let events = down.iter().filter(|k| *k == "EVENT").count();
    assert!(down.iter().any(|k| k == "NEG-MSG"), "{down:?}");
    assert_eq!(events, corpus.len());
    assert_eq!(
        delivered.iter().map(|d| d.messages).sum::<u64>(),
        u64::try_from(counted).unwrap()
    );
    assert_eq!(
        delivered.iter().map(|d| d.events).sum::<u64>(),
        u64::try_from(events).unwrap()
    );
    for d in &delivered {
        assert_eq!(d.relay, RelayId(7));
        assert_eq!(d.bucket_ms.rem_euclid(BUCKET_MS), 0);
        assert!(d.bucket_ms <= d.first_ms && d.first_ms <= d.last_ms);
        assert!(d.last_ms < d.bucket_ms + BUCKET_MS);
    }
    // The live socket: the `OK` at 3 s and the `EOSE` at 5 s; the `NOTICE`, the `AUTH` and the `CLOSED` are not in
    // it. The history socket read only after the `EOSE`.
    let live = delivered.iter().min_by_key(|d| d.first_ms).unwrap();
    assert_eq!(
        (live.first_ms, live.last_ms, live.messages, live.events),
        (asked_ms + 3_000, asked_ms + 5_000, 2, 0)
    );
}

/// A live socket that receives only pongs reports each bucket at its end, and the pongs it received are counted: the
/// `EOSE` and one message for each ping that the relay answered. A relay that answers no ping gets none counted.
/// Source of truth: the pings that the replay relay counted, and its `Hostile::NoPong` mode.
#[tokio::test(start_paused = true)]
async fn pongs_count_and_each_bucket_comes_at_its_end() {
    let net = replay(config(Vec::new(), 1, Vec::new())).await;
    let mut run = spawn_evidence(net.addr(0));
    let mut delivered: Vec<Delivered> = Vec::new();
    while delivered.len() < 3 {
        if let Report::Delivered(d) = run.next().await {
            assert!(
                run.clock.unix_ms() >= d.bucket_ms + BUCKET_MS,
                "a bucket before its end: {d:?}"
            );
            delivered.push(d);
        }
    }
    let rest = run.stop(Stop::Removed).await;
    delivered.extend(rest.into_iter().filter_map(|r| match r {
        Report::Delivered(d) => Some(d),
        _ => None,
    }));
    let pings = net.counters(0).pings;
    assert!(pings >= 9, "{pings}");
    assert_eq!(delivered.iter().map(|d| d.messages).sum::<u64>(), 1 + pings);
    assert_eq!(delivered.iter().map(|d| d.events).sum::<u64>(), 0);
    let buckets: Vec<i64> = delivered.iter().map(|d| d.bucket_ms).collect();
    assert!(buckets.windows(2).all(|w| w[0] < w[1]), "{buckets:?}");

    let deaf = replay(config(Vec::new(), 0, vec![Hostile::NoPong])).await;
    let mut run = spawn_evidence(deaf.addr(0));
    let mut messages = 0;
    loop {
        match run.next().await {
            Report::Delivered(d) => messages += d.messages,
            // Pings with no pong end the socket.
            Report::SessionEnd(e) if e.method == Method::Live => break,
            _ => {}
        }
    }
    for r in run.stop(Stop::Removed).await {
        if let Report::Delivered(d) = r {
            messages += d.messages;
        }
    }
    assert!(deaf.counters(0).pings >= 2);
    assert_eq!(messages, 1, "the EOSE alone");
}

/// The end of the first bucket on the paused clock.
const FIRST_END_MS: i64 = BASE_MS + 40_000;

/// The messages that the history socket of `tap` received and that count, and the `EVENT` messages among them.
fn received(tap: &Tap) -> (u64, u64) {
    let down: Vec<_> = tap.log().into_iter().filter(|f| !f.out).collect();
    let of = |kinds: &[&str]| {
        let n = down.iter().filter(|f| kinds.contains(&f.head().0)).count();
        u64::try_from(n).unwrap()
    };
    (of(&["EVENT", "EOSE", "OK", "NEG-MSG"]), of(&["EVENT"]))
}

/// The messages and the `EVENT` messages of `delivered`, summed.
fn summed(delivered: &[Delivered]) -> (u64, u64) {
    let sum = |of: fn(&Delivered) -> u64| delivered.iter().map(of).sum();
    (sum(|d| d.messages), sum(|d| d.events))
}

/// Runs every task that can run, with the paused clock held. The counts that came go to `delivered`, a spot check of a
/// walk gets no ids; the sessions that ended.
async fn settle(run: &mut Run, delivered: &mut Vec<Delivered>) -> usize {
    let mut ended = 0;
    for _ in 0..TURNS {
        turn().await;
        while let Ok(r) = run.reports.try_recv() {
            match r {
                Report::Delivered(d) => delivered.push(d),
                Report::Checkpoint { session, .. } => run.actor.check(session, Vec::new()),
                Report::SessionEnd(_) => ended += 1,
                _ => {}
            }
        }
    }
    ended
}

/// The window of the walks below: every event of `synthetic` and of `sized_at`.
fn whole() -> Window {
    Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + DAY,
    }
}

/// What a walk waits for past the end of a bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The credit of its next page: the governor lowered it to 1 B.
    Credit,
    /// The slot of its next page: other requests filled the ceiling of its host.
    Slot,
    /// The permit of a message that it read: the page holds more than its reservation of 500 × 2,500 B
    /// (docs/spec/flow.md#permits, item 3), at a credit of 1 B.
    Permit,
}

/// A walk that waits past the end of a bucket for credit, for a request slot or for the permit of a message reports the
/// bucket at its end, not a millisecond before, with each message that its socket received in it. A bucket in which it
/// waits and receives nothing gives no report. When the wait ends the walk goes on, and each message is in one report.
/// Source of truth: docs/spec/collect.md#backoff (the row of a bucket is written when the bucket ends), the waits that
/// the tap plays on the paused clock, and its log of the frames it sent.
#[tokio::test(start_paused = true)]
async fn a_walk_that_waits_reports_its_bucket_at_its_end() {
    for held in [Held::Credit, Held::Slot, Held::Permit] {
        let corpus = synthetic(3);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let page = match held {
            Held::Credit | Held::Slot => corpus,
            Held::Permit => (1..=3)
                .map(|s| sized_at(480_000, SYNTHETIC_BASE + s))
                .collect(),
        };
        let limits: Arc<OnceLock<(Pool, Table, RelayUrl)>> = Arc::default();
        let (hold, first) = (limits.clone(), AtomicBool::new(true));
        let play = Play {
            up: Box::new(move |text| {
                if !text.starts_with(r#"["REQ""#) || !first.swap(false, Ordering::SeqCst) {
                    return Up::Pass(text.to_owned());
                }
                // The first page has its permit and its slot; what the walk needs next is not there.
                let (pool, table, url) = hold.get().unwrap();
                match held {
                    Held::Credit | Held::Permit => {
                        pool.credit().set(1);
                    }
                    Held::Slot => while table.try_request(url).is_ok() {},
                }
                let sub = text.split('"').nth(3).unwrap();
                let mut answer: Vec<(Duration, String)> = (0..)
                    .map(Duration::from_secs)
                    .zip(&page)
                    .map(|(at, e)| {
                        let e = String::from_utf8(e.to_json()).unwrap();
                        (at, format!(r#"["EVENT","{sub}",{e}]"#))
                    })
                    .collect();
                answer.push((Duration::from_secs(3), format!(r#"["EOSE","{sub}"]"#)));
                Up::Later(answer)
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_history_evidence(tap.addr);
        let of = (run.pool.clone(), run.table.clone(), run.url.clone());
        assert!(limits.set(of).is_ok());

        // The page comes at 25, 26 and 27 s, its `EOSE` at 28 s; the bucket ends at 40 s.
        tokio::time::advance(Duration::from_secs(25)).await;
        run.actor
            .history(whole(), Class::Paged, SessionId(100), None);
        let mut delivered = Vec::new();
        for _ in 0..3 {
            assert_eq!(settle(&mut run, &mut delivered).await, 0, "{held:?}");
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        settle(&mut run, &mut delivered).await;
        tokio::time::advance(Duration::from_millis(11_999)).await;
        settle(&mut run, &mut delivered).await;
        assert_eq!(run.clock.unix_ms(), FIRST_END_MS - 1);
        assert_eq!(delivered, Vec::new(), "{held:?}: before the end");
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(settle(&mut run, &mut delivered).await, 0, "{held:?}");
        assert_eq!(run.clock.unix_ms(), FIRST_END_MS);
        // The `EOSE` behind a message that waits for its permit is not read yet.
        let (last, messages) = match held {
            Held::Credit | Held::Slot => (28_000, 4),
            Held::Permit => (27_000, 3),
        };
        let bucket = Delivered {
            relay: RelayId(7),
            bucket_ms: FIRST_END_MS - BUCKET_MS,
            first_ms: BASE_MS + 25_000,
            last_ms: BASE_MS + last,
            events: 3,
            messages,
        };
        assert_eq!(delivered, vec![bucket], "{held:?}: at the end");
        let asked = tap.log().iter().filter(|f| f.head().0 == "REQ").count();
        assert_eq!(asked, 1, "{held:?}: the walk waits");

        if held == Held::Slot {
            assert!(run.actor.status().host_wait);
            tokio::time::advance(Duration::from_secs(60)).await;
        } else {
            // The whole next bucket passes with no message.
            tokio::time::advance(Duration::from_secs(300)).await;
            settle(&mut run, &mut delivered).await;
            assert_eq!(delivered, vec![bucket], "{held:?}: an empty bucket");
            run.pool.credit().set(POOL_BYTES);
        }
        assert_eq!(settle(&mut run, &mut delivered).await, 1, "{held:?}");
        assert!(
            delivered[1..].iter().all(|d| d.first_ms > FIRST_END_MS),
            "{held:?}: {delivered:?}"
        );
        assert_eq!(summed(&delivered), received(&tap), "{held:?}");
        assert_eq!(run.stop(Stop::Removed).await.len(), 0, "{held:?}");
    }
}

/// A socket that the relay drops in the middle of a bucket loses none of its messages, and a walk that ends at the
/// very end of a bucket counts none twice: its last message before the end is in the report of that bucket, those at
/// the end in the next one. Source of truth: the waits of the tap on the paused clock, and its log.
#[tokio::test(start_paused = true)]
async fn a_lost_socket_and_an_end_at_the_bucket_end_count_once() {
    let corpus = synthetic(2);
    let net = replay(config(corpus.clone(), 1, Vec::new())).await;
    let asked = AtomicUsize::new(0);
    let play = Play {
        up: Box::new(move |text| {
            if !text.starts_with(r#"["REQ""#) {
                return Up::Pass(text.to_owned());
            }
            let sub = text.split('"').nth(3).unwrap();
            let event = |i: usize| {
                let e = String::from_utf8(corpus[i].to_json()).unwrap();
                format!(r#"["EVENT","{sub}",{e}]"#)
            };
            match asked.fetch_add(1, Ordering::SeqCst) {
                0 => Up::Later(vec![(Duration::ZERO, event(0))]),
                1 => Up::Later(vec![
                    (Duration::from_millis(9_999), event(1)),
                    (Duration::from_secs(10), format!(r#"["EOSE","{sub}"]"#)),
                ]),
                _ => Up::Pass(text.to_owned()),
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_history_evidence(tap.addr);
    let mut delivered = Vec::new();
    tokio::time::advance(Duration::from_secs(30)).await;
    run.actor
        .history(whole(), Class::Paged, SessionId(100), None);
    assert_eq!(settle(&mut run, &mut delivered).await, 0);
    tap.reset.notify_waiters();
    assert_eq!(
        settle(&mut run, &mut delivered).await,
        1,
        "the socket ended"
    );
    run.actor
        .history(whole(), Class::Paged, SessionId(101), None);
    assert_eq!(settle(&mut run, &mut delivered).await, 0);
    tokio::time::advance(Duration::from_millis(9_999)).await;
    assert_eq!(settle(&mut run, &mut delivered).await, 0);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(settle(&mut run, &mut delivered).await, 1, "the walk ended");
    assert_eq!(run.clock.unix_ms(), FIRST_END_MS);

    let times: Vec<_> = delivered
        .iter()
        .map(|d| (d.first_ms, d.last_ms, d.events.min(1)))
        .collect();
    assert_eq!(
        times,
        vec![
            (BASE_MS + 30_000, BASE_MS + 30_000, 1),
            (FIRST_END_MS - 1, FIRST_END_MS - 1, 1),
            (FIRST_END_MS, FIRST_END_MS, 1),
        ]
    );
    assert_eq!(summed(&delivered), received(&tap));
    assert_eq!(run.stop(Stop::Removed).await.len(), 0);
}

/// The runtime turns that the test gives the actors at each step of the clock: every handshake in flight ends at the
/// instant it started (`Run::held`).
const TURNS: usize = 1_000;
const STEP: Duration = Duration::from_millis(100);
/// Steps before the test gives up: a hang guard.
const STEPS: usize = 6_000;

/// `per` relays on each of `addrs` addresses start at once, all beside one table, paced at `gap` when given: the
/// times at which their relays accepted the upgrades, in order. The test moves the paused clock itself, so no timer
/// fires while a handshake runs.
async fn start_many(addrs: u8, per: usize, gap: Option<Duration>) -> Vec<Instant> {
    let mut nets = Vec::new();
    for k in 1..=addrs {
        let ip = Ipv4Addr::new(127, 0, 0, k);
        let net = bigbrotr_replay::Server::spawn_on(ip, config(Vec::new(), per, Vec::new()))
            .await
            .unwrap();
        nets.push(net);
    }
    let at: Vec<_> = nets
        .iter()
        .flat_map(|n| (0..per).map(|r| n.addr(r)))
        .collect();
    let first = spawn_evidence(at[0]);
    if let Some(gap) = gap {
        first.table.pace(gap);
    }
    let mut runs: Vec<Run> = at[1..]
        .iter()
        .zip(8..)
        .map(|(at, id)| first.beside(*at, RelayId(id)))
        .collect();
    runs.push(first);
    let mut dialled = vec![false; runs.len()];
    for _ in 0..STEPS {
        for _ in 0..TURNS {
            turn().await;
        }
        for (run, done) in runs.iter_mut().zip(&mut dialled) {
            while let Ok(r) = run.reports.try_recv() {
                if let Report::Dial(d) = r {
                    assert!(d.outcome.is_ok(), "{d:?}");
                    *done = true;
                }
            }
        }
        if dialled.iter().all(|d| *d) {
            let mut accepted: Vec<Instant> = nets
                .iter()
                .flat_map(|n| (0..per).flat_map(|r| n.counters(r).upgrades))
                .collect();
            assert_eq!(accepted.len(), runs.len());
            accepted.sort();
            return accepted;
        }
        tokio::time::advance(STEP).await;
    }
    panic!("not every actor dialled");
}

/// Restricted: the new connections of a process keep the gap that the caller gives, over all hosts and addresses:
/// 40 relays on 4 addresses that start at once, at a gap of 200 ms (the census part at the default key, 20), open at
/// least 200 ms apart and at most 5 in any second; without the pace the limit of each address alone lets 16 through
/// in the first second.
#[tokio::test(start_paused = true)]
async fn new_connections_keep_the_global_pace() {
    let gap = Duration::from_millis(200);
    let paced = start_many(4, 10, Some(gap)).await;
    let closest = paced.windows(2).map(|w| w[1] - w[0]).min().unwrap();
    assert!(closest >= gap, "two opens {closest:?} apart");
    assert_eq!(most_within(&paced, Duration::from_secs(1)), 5);
    let free = start_many(4, 10, None).await;
    assert_eq!(most_within(&free, Duration::from_secs(1)), 16);
}

/// Restricted: a part under one open a second holds: at a gap of 4 s (the census part at a key of 1), 6 relays on 6
/// addresses that start at once open at 0, 4, 8, 12, 16 and 20 s, each at its turn and none early.
#[tokio::test(start_paused = true)]
async fn pace_below_one_a_second() {
    let start = Instant::now();
    let opened: Vec<Duration> = start_many(6, 1, Some(Duration::from_secs(4)))
        .await
        .into_iter()
        .map(|t| t - start)
        .collect();
    let want: Vec<Duration> = (0..6).map(|k| Duration::from_secs(4 * k)).collect();
    assert_eq!(opened, want);
}
