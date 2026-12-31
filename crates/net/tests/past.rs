//! Readings of the past over real sockets: what each relay really has against what the reading says of it. The source of
//! truth is the store of the replay relay; the relay side of the protocol is `bigbrotr_replay`.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashSet;

use bigbrotr_core::reading::End;
use bigbrotr_core::{Event, Method, Window};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic_at};
use common::actor::{Record, Run, Spawn, config, replay};

const DAY: u64 = 86_400;

/// The day before the clock of the tests starts.
fn day() -> Window {
    Window {
        t_from: SYNTHETIC_BASE - DAY,
        t_to: SYNTHETIC_BASE,
    }
}

/// 1,700 events in the last 1,700 seconds of `day`, some of them in the same second.
fn corpus() -> Vec<Event> {
    synthetic_at(1_700, SYNTHETIC_BASE - 1_700)
}

async fn relay_of(corpus: Vec<Event>) -> (bigbrotr_replay::Handle, Run) {
    let net = replay(config(corpus, 1, Vec::new())).await;
    let run = Spawn::of(&net, 0).history().start();
    (net, run)
}

// Property: a reading of a time brings each event that the relay has of it once, by pages and by lists alike, and says that
// all of it was read; nothing that the relay has is called gone. Source of truth: the events that the relay was given.
#[tokio::test(start_paused = true)]
async fn a_reading_brings_all_of_its_time() {
    let corpus = corpus();
    for lists in [false, true] {
        let (_net, mut run) = relay_of(corpus.clone()).await;
        let mut record = Record::default();
        let order = record.order(day(), lists);
        let read = run.read(order, &mut record).await;
        assert_eq!(read.ended().end, End::Complete, "lists {lists}");
        let method = if lists { Method::Neg } else { Method::Req };
        assert_eq!((read.began.method, read.read()), (method, day()));
        let ids = read.ids();
        assert_eq!(ids.len(), corpus.len(), "lists {lists}");
        assert!(ids.values().all(|n| *n == 1), "lists {lists}");
        assert!(record.gone.is_empty());
    }
}

// Property: an event that the record has of the relay and the relay has no more is asked once by its id and then counts as
// gone; one that came back is there again. By pages and by lists. Source of truth: the relay, which holds the others alone.
#[tokio::test(start_paused = true)]
async fn what_a_relay_lost_is_gone() {
    let corpus = corpus();
    let (lost, kept) = corpus.split_at(40);
    for lists in [false, true] {
        let (net, mut run) = relay_of(kept.to_vec()).await;
        let mut record = Record::of(&corpus);
        let order = record.order(day(), lists);
        let read = run.read(order, &mut record).await;
        assert_eq!(read.ended().end, End::Complete, "lists {lists}");
        let gone: HashSet<_> = lost.iter().map(|e| e.id).collect();
        assert_eq!(record.gone, gone, "lists {lists}");
        net.publish(0, lost[3].clone());
        let order = record.order(day(), lists);
        run.read(order, &mut record).await;
        assert_eq!(record.gone.len(), gone.len() - 1, "lists {lists}");
        assert!(!record.gone.contains(&lost[3].id));
    }
}
