//! What an actor tells the census of a relay (`Shared::evidence`): its dials, the first answer to each live question, and
//! what each five minutes brought. No wait of ours is ever a delay or a silence of the relay.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_net::actor::{Delivered, Dial, FirstAnswer, Report, Stop};
use bigbrotr_net::addr::Kind;
use bigbrotr_net::dial::DialError;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic_at};
use bigbrotr_replay::tap::Tap;
use bigbrotr_replay::{Hostile, Refusal};
use common::actor::{Record, Run, Spawn, config, replay};
use tokio::time::sleep;

async fn dial(run: &mut Run) -> Dial {
    loop {
        if let Report::Dial(dial) = run.next().await {
            return *dial;
        }
    }
}

async fn answered(run: &mut Run) -> (Option<i64>, FirstAnswer) {
    loop {
        if let Report::Answered { ms, answer, .. } = run.next().await {
            return (ms, answer);
        }
    }
}

// Property: each dial is told with its time and what it met: the address that it reached, or why it failed. Source of
// truth: the relay, its times, and the status that it answers.
#[tokio::test(start_paused = true)]
async fn each_dial_is_told() {
    let refused = Refusal::Upgrade {
        status: 503,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let net = replay(config(Vec::new(), 1, vec![Hostile::Refuse(refused)])).await;
    let start = |relay| {
        let mut spawn = Spawn::of(&net, relay);
        spawn.evidence = true;
        spawn.start()
    };
    let mut run = start(0);
    let (from, opened) = (run.now_ms(), dial(&mut run).await);
    assert_eq!((opened.kind, opened.at_ms), (Kind::Live, from));
    assert_eq!(opened.outcome.unwrap().peer, Some(net.addr(0)));

    let mut run = start(1);
    let failed = dial(&mut run).await.outcome.unwrap_err();
    assert_eq!(failed.reason, DialError::Http(503));
    assert_eq!(failed.peer, Some(net.addr(1)));
    let from = run.now_ms();
    let again = dial(&mut run).await;
    assert!(again.at_ms > from);
}

// Property: the first answer to a live question is told once, whatever it is, with the time that the relay took, and with
// none when we did not read all of that time. A challenge is told, and what follows it too. Source of truth: the mode of each relay and the times of its frames.
#[tokio::test(start_paused = true)]
async fn the_first_answer() {
    let silent = Hostile::Refuse(Refusal::Notice("we are busy"));
    let slow = Hostile::Refuse(Refusal::Notice("slow down please"));
    let modes = vec![Hostile::AuthRead, Hostile::NoEose, silent, slow];
    let net = replay(config(Vec::new(), 1, modes)).await;
    for (relay, want) in [
        (0, FirstAnswer::Eose),
        (1, FirstAnswer::Auth),
        (2, FirstAnswer::Event),
        (3, FirstAnswer::Silence),
        (4, FirstAnswer::SlowDown),
    ] {
        for held in [false, true] {
            let mut spawn = Spawn::of(&net, relay);
            spawn.evidence = true;
            let mut run = spawn.start();
            run.actor.hold_reads(held);
            sleep(Duration::from_secs(8)).await;
            run.actor.hold_reads(false);
            if want == FirstAnswer::Event {
                net.publish(relay, synthetic_at(1, SYNTHETIC_BASE).remove(0));
            }
            let (ms, answer) = answered(&mut run).await;
            assert_eq!(answer, want, "held {held}");
            let took = match want {
                FirstAnswer::Event => 8_000,
                FirstAnswer::Silence | FirstAnswer::SlowDown => 30_000,
                _ => 0,
            };
            assert_eq!(ms, (!held).then_some(took), "{want:?} held {held}");
            sleep(Duration::from_secs(100)).await;
            let told = run.stop(Stop::Clean).await;
            let after: Vec<_> = told
                .iter()
                .filter_map(|r| match r {
                    Report::Answered { answer, .. } => Some(answer),
                    _ => None,
                })
                .collect();
            let is_right = match want {
                FirstAnswer::Auth => matches!(after[..], [FirstAnswer::Closed(_)]),
                _ => after.is_empty(),
            };
            assert!(is_right, "{want:?} then {after:?}");
        }
    }
}

// Property: each message that came counts once, in the five minutes of its arrival, whichever socket brought it. Source of
// truth: the frames on the wire, of 700 events of the past and of 40 live ones, one every 25 s.
#[tokio::test(start_paused = true)]
async fn what_each_five_minutes_brought() {
    let past = synthetic_at(700, SYNTHETIC_BASE - 700);
    let net = replay(config(past, 1, Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut spawn = Spawn::at(tap.addr);
    spawn.evidence = true;
    let mut run = spawn.start();
    let order = Record::default().order(
        bigbrotr_core::Window {
            t_from: 0,
            t_to: SYNTHETIC_BASE,
        },
        false,
    );
    run.actor.read(order);
    let mut sent_ms = Vec::new();
    let mut told: Vec<Delivered> = Vec::new();
    for event in synthetic_at(40, SYNTHETIC_BASE + 60) {
        sent_ms.push(run.now_ms());
        net.publish(0, event);
        let until = tokio::time::Instant::now() + Duration::from_secs(25);
        while let Ok(report) = tokio::time::timeout_at(until, run.reports.recv()).await {
            match report.unwrap() {
                Report::Delivered(delivered) => told.push(delivered),
                Report::Judge { reply, .. } => _ = reply.send(Default::default()),
                _ => {}
            }
        }
    }
    let rest = run.stop(Stop::Clean).await;
    told.extend(rest.into_iter().filter_map(|r| match r {
        Report::Delivered(delivered) => Some(delivered),
        _ => None,
    }));
    let bucket = |ms: i64| ms - ms.rem_euclid(300_000);
    for d in &told {
        assert_eq!(bucket(d.first_ms), d.bucket_ms);
        assert_eq!(bucket(d.last_ms), d.bucket_ms);
        assert!(d.messages >= d.events);
    }
    let mut buckets: Vec<i64> = sent_ms.iter().map(|ms| bucket(*ms)).collect();
    buckets.dedup();
    let events = |at: i64| -> usize {
        let of = told.iter().filter(|d| d.bucket_ms == at);
        of.map(|d| usize::try_from(d.events).unwrap()).sum()
    };
    for at in &buckets[1..] {
        let live = sent_ms.iter().filter(|ms| bucket(**ms) == *at);
        assert_eq!(events(*at), live.count());
    }
    let wire = tap
        .log()
        .into_iter()
        .filter(|f| !f.out && f.head().0 == "EVENT");
    assert_eq!(
        told.iter().map(|d| d.events).sum::<u64>(),
        u64::try_from(wire.count()).unwrap()
    );
}
